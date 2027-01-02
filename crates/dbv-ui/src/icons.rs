//! Iconos incluidos en el programa.

use std::borrow::Cow;

use gpui_kit::{
    AssetSource, Result, SharedString,
    assets::{Assets, IconName, icon_assets},
    component::Icon,
};

// Los que usa la aplicación y no traen los componentes.
icon_assets!(
    Own,
    [
        Activity,
        ArrowLeft,
        Ban,
        Box,
        Braces,
        CircleCheck,
        CircleStop,
        CircleX,
        Code,
        Database,
        Download,
        FileCode,
        FilePlus,
        FileUp,
        Files,
        FolderInput,
        FolderOpen,
        FolderPlus,
        Hash,
        Info,
        KeyRound,
        Layers,
        Link,
        List,
        ListChecks,
        ListOrdered,
        ListTree,
        Lock,
        Moon,
        Palette,
        PanelRight,
        Pencil,
        Play,
        Route,
        ScrollText,
        Search,
        Server,
        SquareFunction,
        SquareTerminal,
        Sun,
        Table,
        Table2,
        TextAlignStart,
        Trash,
        TriangleAlert,
        Type,
        Undo2,
        Upload,
        X,
        Zap,
    ]
);

/// El icono de la aplicación, en color. El archivo declara el tamaño al que se
/// dibuja, 24 px: con uno mayor se reduce después y se ven los bordes dentados.
pub const LOGO: &str = "ferroquery.svg";

/// Logotipos de los motores. Solo cuenta su silueta: el color lo pone quien los dibuja.
const ENGINES: [(&str, &str, &[u8]); 5] = [
    (
        "postgres",
        "engines/postgres.svg",
        include_bytes!("../assets/engines/postgres.svg"),
    ),
    (
        "mysql",
        "engines/mysql.svg",
        include_bytes!("../assets/engines/mysql.svg"),
    ),
    (
        "sqlserver",
        "engines/sqlserver.svg",
        include_bytes!("../assets/engines/sqlserver.svg"),
    ),
    (
        "mongodb",
        "engines/mongodb.svg",
        include_bytes!("../assets/engines/mongodb.svg"),
    ),
    (
        "redis",
        "engines/redis.svg",
        include_bytes!("../assets/engines/redis.svg"),
    ),
];

/// Logotipo del motor con ese identificador.
pub(crate) fn engine(id: &str) -> Icon {
    match ENGINES.iter().find(|(engine, ..)| *engine == id) {
        Some((_, path, _)) => Icon::empty().path(*path),
        None => Icon::new(IconName::Database),
    }
}

pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(include_bytes!("../assets/ferroquery.svg").into()));
        }
        if let Some((.., bytes)) = ENGINES.iter().find(|(_, engine, _)| *engine == path) {
            return Ok(Some((*bytes).into()));
        }
        match Own.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(Own.list(path)?);
        let images = ENGINES.iter().map(|(_, path, _)| *path).chain([LOGO]);
        paths.extend(
            images
                .filter(|image| image.starts_with(path))
                .map(SharedString::from),
        );
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_is_included() {
        assert!(matches!(Icons.load(LOGO), Ok(Some(_))));
    }

    #[test]
    fn every_engine_has_its_logo() {
        let paths = Icons.list("engines/").unwrap();
        for engine in ["postgres", "mysql", "sqlserver", "mongodb", "redis"] {
            let path = format!("engines/{engine}.svg");
            assert!(matches!(Icons.load(&path), Ok(Some(_))), "{path}");
            assert!(paths.iter().any(|listed| *listed == path), "{path}");
        }
    }

    #[test]
    fn every_icon_in_use_is_included() {
        for icon in [
            IconName::ArrowLeft,
            IconName::Type,
            IconName::ListOrdered,
            IconName::List,
            IconName::Layers,
            IconName::Hash,
            IconName::Braces,
            IconName::Box,
            IconName::Activity,
            IconName::Ban,
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::CircleCheck,
            IconName::CircleStop,
            IconName::CircleX,
            IconName::Code,
            IconName::Database,
            IconName::Download,
            IconName::Eye,
            IconName::FileCode,
            IconName::FilePlus,
            IconName::FileUp,
            IconName::Files,
            IconName::Folder,
            IconName::FolderInput,
            IconName::FolderOpen,
            IconName::FolderPlus,
            IconName::Info,
            IconName::KeyRound,
            IconName::Link,
            IconName::ListChecks,
            IconName::ListTree,
            IconName::Lock,
            IconName::Moon,
            IconName::Sun,
            IconName::Palette,
            IconName::PanelRight,
            IconName::Pencil,
            IconName::Play,
            IconName::Plus,
            IconName::RefreshCw,
            IconName::Route,
            IconName::ScrollText,
            IconName::Search,
            IconName::Server,
            IconName::SquareFunction,
            IconName::SquareTerminal,
            IconName::Star,
            IconName::Table,
            IconName::Table2,
            IconName::TextAlignStart,
            IconName::Trash,
            IconName::TriangleAlert,
            IconName::Undo2,
            IconName::Upload,
            IconName::X,
            IconName::Zap,
        ] {
            let path = icon.path();
            assert!(matches!(Icons.load(&path), Ok(Some(_))), "{path}");
        }
    }
}
