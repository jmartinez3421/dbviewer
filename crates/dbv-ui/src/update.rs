//! Aviso de versiones nuevas, al pie de la ventana.

use std::{future::Future, time::Duration};

use dbv_update::{Bundle, Feed, Release, Staged, UpdateError, Version, from_hex};
use gpui_kit::{
    Context, EventEmitter, IntoElement, ParentElement as _, Render, Styled as _, Task, Window,
    actions,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
};
use tokio::{runtime::Handle, sync::watch};

use crate::style::{self, Tone};

actions!(update, [CheckForUpdates]);

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const RELEASES: &str = "https://github.com/jmartinez3421/ferroquery/releases";
/// La privada está en los secretos del repositorio: véase `docs/desarrollo.md`.
const PUBLIC_KEY: &str = include_str!("../macos/update.pub");

/// Deja que la ventana se abra antes de usar la red.
pub const FIRST_CHECK: Duration = Duration::from_secs(5);
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// La aplicación instalada y de dónde se actualiza. Al ejecutarla desde el código
/// no hay nada que actualizar.
pub fn installed() -> Option<(Bundle, Feed)> {
    let bundle = Bundle::containing(&std::env::current_exe().ok()?)?;
    let feed = Feed {
        address: RELEASES.into(),
        public_key: from_hex(PUBLIC_KEY.trim())?,
    };
    Some((bundle, feed))
}

enum State {
    /// Nada que enseñar.
    Idle,
    Checking,
    Available(Release),
    Downloading(Release, u8),
    /// Se instala al reiniciar o al salir.
    Ready(Version, Staged),
    UpToDate,
    Failed(UpdateError),
}

/// Se pidió reiniciar. Antes hay que comprobar que no se pierde nada.
pub struct RestartRequested;

pub struct Updater {
    runtime: Handle,
    bundle: Bundle,
    feed: Feed,
    current: Version,
    state: State,
    /// La versión que el usuario dejó para más tarde.
    postponed: Option<Version>,
    /// Si al salir hay que volver a abrir la aplicación.
    reopen: bool,
    /// Búsqueda o descarga en curso. Al soltarla, se cancela.
    working: Option<Task<()>>,
    _schedule: Task<()>,
}

impl EventEmitter<RestartRequested> for Updater {}

impl Updater {
    pub fn new(
        runtime: Handle,
        bundle: Bundle,
        feed: Feed,
        current: &str,
        cx: &mut Context<Self>,
    ) -> Self {
        bundle.clean();
        let schedule = cx.spawn(async move |updater, cx| {
            let mut wait = FIRST_CHECK;
            loop {
                cx.background_executor().timer(wait).await;
                let checked = updater.update(cx, |updater, cx| updater.check(false, cx));
                if checked.is_err() {
                    return;
                }
                wait = CHECK_EVERY;
            }
        });
        cx.on_app_quit(|updater, _| {
            // Si falla, la próxima vez se vuelve a ofrecer.
            if let Ok(Some(staged)) = updater.install()
                && updater.reopen
            {
                let _ = staged.open_after_exit();
            }
            async {}
        })
        .detach();
        Self {
            runtime,
            bundle,
            feed,
            current: current.parse().expect("la versión del programa es válida"),
            state: State::Idle,
            postponed: None,
            reopen: false,
            working: None,
            _schedule: schedule,
        }
    }

    /// La pidió el usuario: responde aunque no haya nada nuevo.
    pub fn check_now(&mut self, cx: &mut Context<Self>) {
        self.postponed = None;
        self.check(true, cx);
    }

    fn check(&mut self, asked: bool, cx: &mut Context<Self>) {
        let busy = matches!(
            self.state,
            State::Checking | State::Downloading(..) | State::Ready(..)
        );
        if busy {
            return;
        }
        if asked {
            self.show(State::Checking, cx);
        }
        let (feed, current) = (self.feed.clone(), self.current);
        let found = self.run(async move { feed.newer_than(current).await });
        self.working = Some(cx.spawn(async move |updater, cx| {
            let found = found.await;
            let _ = updater.update(cx, |updater, cx| match found {
                Ok(Some(release)) if updater.postponed != Some(release.version) => {
                    updater.show(State::Available(release), cx);
                }
                Ok(None) if asked => updater.show(State::UpToDate, cx),
                Err(error) if asked => updater.show(State::Failed(error), cx),
                // Sin conexión, por ejemplo: ya se volverá a intentar.
                _ => {}
            });
        }));
    }

    fn download(&mut self, release: Release, cx: &mut Context<Self>) {
        let (progress, mut received) = watch::channel(0);
        let (bundle, feed, wanted) = (self.bundle.clone(), self.feed.clone(), release.clone());
        let staged = self.run(async move {
            let report = move |percent| {
                let _ = progress.send(percent);
            };
            bundle.stage(&feed, &wanted, report).await
        });
        let version = release.version;
        self.show(State::Downloading(release, 0), cx);
        self.working = Some(cx.spawn(async move |updater, cx| {
            // El canal se cierra al terminar.
            while received.changed().await.is_ok() {
                let percent = *received.borrow_and_update();
                let _ = updater.update(cx, |updater, cx| {
                    if let State::Downloading(_, shown) = &mut updater.state {
                        *shown = percent;
                        cx.notify();
                    }
                });
            }
            let staged = staged.await;
            let _ = updater.update(cx, |updater, cx| {
                let state = match staged {
                    Ok(staged) => State::Ready(version, staged),
                    Err(error) => State::Failed(error),
                };
                updater.show(state, cx);
            });
        }));
    }

    /// Ejecuta un trabajo fuera de la interfaz. Al soltar el resultado, se cancela.
    fn run<T: Send + 'static, W>(
        &self,
        work: W,
    ) -> impl Future<Output = Result<T, UpdateError>> + use<T, W>
    where
        W: Future<Output = Result<T, UpdateError>> + Send + 'static,
    {
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn_on(work, &self.runtime);
        async move {
            let stopped = || UpdateError("La actualización se interrumpió.".into());
            match tasks.join_next().await {
                Some(Ok(result)) => result,
                _ => Err(stopped()),
            }
        }
    }

    fn show(&mut self, state: State, cx: &mut Context<Self>) {
        self.state = state;
        cx.notify();
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        if let State::Available(release) | State::Downloading(release, _) = &self.state {
            self.postponed = Some(release.version);
        }
        self.working = None;
        self.show(State::Idle, cx);
    }

    /// Cambia la aplicación por la descargada, si hay alguna.
    fn install(&mut self) -> Result<Option<Staged>, UpdateError> {
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Ready(_, staged) => staged.install().map(|()| Some(staged)),
            _ => Ok(None),
        }
    }

    /// Si se sale respondiendo a una pregunta, vuelve a abrir la aplicación o no.
    pub fn reopen_after_exit(&mut self, reopen: bool) {
        self.reopen = reopen;
    }

    /// Instala la versión descargada y vuelve a abrir la aplicación.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        let reopened = self.install().and_then(|staged| match staged {
            Some(staged) => staged.open_after_exit(),
            None => Ok(()),
        });
        match reopened {
            Ok(()) => cx.quit(),
            Err(error) => self.show(State::Failed(error), cx),
        }
    }
}

impl Render for Updater {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (tone, text) = match &self.state {
            State::Idle => return div(),
            State::Checking => (Tone::Quiet, "Buscando actualizaciones…".to_owned()),
            State::Available(release) => {
                let text = format!("Ferroquery {} está disponible.", release.version);
                (Tone::Success, text)
            }
            State::Downloading(release, percent) => {
                let text = match percent {
                    100 => format!("Comprobando Ferroquery {}…", release.version),
                    _ => format!("Descargando Ferroquery {}… {percent} %", release.version),
                };
                (Tone::Quiet, text)
            }
            State::Ready(version, _) => {
                let text = format!("Ferroquery {version} está lista. Se instalará al salir.");
                (Tone::Success, text)
            }
            State::UpToDate => {
                let text = format!("Tienes la última versión, la {}.", self.current);
                (Tone::Success, text)
            }
            State::Failed(error) => (Tone::Danger, error.0.clone()),
        };
        let border = cx.theme().border;
        let bar = style::notice("update", tone, text, cx)
            .border_b_0()
            .border_t_1()
            .border_color(border)
            .child(div().flex_1());
        let close = |label: &'static str| {
            Button::new("update-close")
                .ghost()
                .small()
                .label(label)
                .on_click(cx.listener(|updater, _, _, cx| updater.dismiss(cx)))
        };
        match &self.state {
            State::Available(release) => {
                let (version, release) = (release.version, release.clone());
                let notes = Button::new("update-notes")
                    .ghost()
                    .small()
                    .label("Novedades");
                let accept = Button::new("update-accept").primary().small();
                bar.child(notes.on_click(move |_, _, cx| {
                    cx.open_url(&format!("{RELEASES}/tag/v{version}"));
                }))
                .child(close("Más tarde"))
                .child(accept.label("Actualizar").on_click(
                    cx.listener(move |updater, _, _, cx| updater.download(release.clone(), cx)),
                ))
            }
            State::Downloading(..) => bar.child(close("Cancelar")),
            State::Ready(..) => {
                let restart = Button::new("update-restart").primary().small();
                bar.child(
                    restart
                        .label("Reiniciar ahora")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(RestartRequested))),
                )
            }
            State::Failed(_) => {
                let manual = Button::new("update-manual").ghost().small();
                bar.child(
                    manual
                        .label("Abrir la página de descargas")
                        .on_click(|_, _, cx| cx.open_url(&format!("{RELEASES}/latest"))),
                )
                .child(close("Cerrar"))
            }
            _ => bar.child(close("Cerrar")),
        }
    }
}
