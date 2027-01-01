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
        FileUp,
        Files,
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

pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match Own.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(Own.list(path)?);
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::assets::IconName;

    use super::*;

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
            IconName::FileUp,
            IconName::Files,
            IconName::Folder,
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
