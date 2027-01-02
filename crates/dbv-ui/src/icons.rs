//! Iconos incluidos en el programa.

use std::borrow::Cow;

use gpui_kit::{
    AssetSource, Result, SharedString,
    assets::{Assets, icon_assets},
};

// Los que usa la aplicación y no traen los componentes.
icon_assets!(
    Own,
    [
        ArrowLeft,
        Ban,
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
        Info,
        KeyRound,
        Link,
        ListChecks,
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
        Undo2,
        Upload,
        X,
        Zap,
    ]
);

/// El icono de la aplicación, en color. El archivo declara el tamaño al que se
/// dibuja, 24 px: con uno mayor se reduce después y se ven los bordes dentados.
pub const LOGO: &str = "ferroquery.svg";

pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(include_bytes!("../assets/ferroquery.svg").into()));
        }
        match Own.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(Own.list(path)?);
        if LOGO.starts_with(path) {
            paths.push(LOGO.into());
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::assets::IconName;

    use super::*;

    #[test]
    fn the_logo_is_included() {
        assert!(matches!(Icons.load(LOGO), Ok(Some(_))));
    }

    #[test]
    fn every_icon_in_use_is_included() {
        for icon in [
            IconName::ArrowLeft,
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
