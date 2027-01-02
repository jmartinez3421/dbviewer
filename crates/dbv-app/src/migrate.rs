//! Traer las conexiones y las consultas de otra aplicación.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use dbv_core::{
    connector::BoxFuture,
    migrate::{Found, FoundConnection, Script},
    profile::{PasswordMode, Profile, SecretKind, StorageError},
};

use crate::{
    connections::{Connections, Passwords},
    files::save_loose,
};

/// Carpeta, junto a las de las conexiones, para las consultas que no son de ninguna.
const LOOSE: &str = "Scripts de DBeaver";

/// Lo que se ha traído.
#[derive(Debug, Default)]
pub struct Report {
    pub connections: usize,
    pub scripts: usize,
    /// Dónde están las consultas que no son de ninguna conexión, si las había.
    pub loose: Option<PathBuf>,
    pub failures: Vec<String>,
}

impl Connections {
    /// Busca lo que tiene guardado la otra aplicación, en `folder` o donde suela estar.
    /// `None` si no está.
    pub fn find_others(
        &self,
        folder: Option<PathBuf>,
    ) -> BoxFuture<'static, Result<Option<Found>, StorageError>> {
        self.blocking(move |this| {
            let Some(app) = &this.other_app else {
                return Ok(None);
            };
            match folder.or_else(|| app.locate()) {
                Some(folder) => app.read(&folder).map(Some),
                None => Ok(None),
            }
        })
    }

    /// Crea las conexiones y guarda las consultas. Lo que falle no impide lo demás.
    pub fn adopt(
        &self,
        connections: Vec<FoundConnection>,
        loose: Vec<Script>,
    ) -> BoxFuture<'static, Report> {
        let this = self.clone();
        self.spawn(async move {
            let mut report = Report::default();
            for found in connections {
                let name = found.name.clone();
                if let Err(error) = this.adopt_one(found, &mut report).await {
                    report.failures.push(format!("«{name}»: {error}"));
                }
            }
            if let Some((_, disk)) = this.files.clone()
                && !loose.is_empty()
            {
                let saved = this.blocking(move |_| {
                    let folder = disk.home().join(LOOSE);
                    (save_loose(&*disk, &folder, &loose), folder)
                });
                let ((count, failures), folder) = saved.await;
                report.scripts += count;
                report.loose = (count > 0).then_some(folder);
                report.failures.extend(failures);
            }
            report
        })
    }

    async fn adopt_one(
        &self,
        found: FoundConnection,
        report: &mut Report,
    ) -> Result<(), StorageError> {
        let connector = self.connector(&found.engine)?;
        let mut target = found.target;
        // Si cada sesión llega a todas, una consulta no lleva la suya: se usa la de la
        // conexión.
        let bound = connector.database(&target).is_some();
        if !bound && target.database.is_empty() {
            target.database = usual_database(&found.scripts);
        }
        let mut profile = Profile {
            id: Self::new_id(),
            name: found.name,
            engine: found.engine,
            target,
            password: PasswordMode::Saved,
            history: true,
            production: found.production,
            color: found.color,
        };
        let passwords = Passwords {
            database: found.password,
            tunnel: found.tunnel,
        };
        // Si falta alguna, se piden al abrirla.
        let complete = profile.needs().iter().all(|kind| match kind {
            SecretKind::Database => passwords.database.is_some(),
            SecretKind::Tunnel => passwords.tunnel.is_some(),
        });
        if !complete {
            profile.password = PasswordMode::Ask;
        }
        self.save(profile.clone(), passwords).await?;
        report.connections += 1;

        if let Some(files) = self.files_of(&profile, connector.syntax().language)
            && !found.scripts.is_empty()
        {
            let mut scripts = found.scripts;
            for script in &mut scripts {
                script.database = script.database.take().filter(|_| bound);
            }
            let (count, failures) = files.add_all(scripts).await?;
            report.scripts += count;
            report.failures.extend(failures);
        }
        Ok(())
    }
}

/// La que usan más consultas.
fn usual_database(scripts: &[Script]) -> String {
    let mut counts = BTreeMap::<_, usize>::new();
    for database in scripts.iter().filter_map(|script| script.database.as_ref()) {
        *counts.entry(database).or_default() += 1;
    }
    let usual = counts.into_iter().max_by_key(|(_, count)| *count);
    usual.map_or_else(String::new, |(database, _)| database.clone())
}

/// Cuáles de las encontradas ya están entre las guardadas, por su posición.
pub fn known(found: &[FoundConnection], saved: &[Profile]) -> BTreeSet<usize> {
    let same = |found: &FoundConnection, saved: &Profile| {
        let (a, b) = (&found.target, &saved.target);
        // La base de datos puede haberla puesto la importación.
        let database = a.database.is_empty() || a.database == b.database;
        let tunnel = |target: &dbv_core::connector::Target| {
            target.tunnel.as_ref().map(|tunnel| tunnel.host.clone())
        };
        found.engine == saved.engine
            && (&a.host, a.port, &a.user) == (&b.host, b.port, &b.user)
            && database
            && tunnel(a) == tunnel(b)
    };
    let found = found.iter().enumerate();
    found
        .filter(|(_, found)| saved.iter().any(|saved| same(found, saved)))
        .map(|(index, _)| index)
        .collect()
}
