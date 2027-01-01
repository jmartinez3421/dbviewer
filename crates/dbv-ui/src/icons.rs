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
        Code,
        Database,
        FileUp,
        Files,
        KeyRound,
        Link,
        ListTree,
        SquareFunction,
        SquareTerminal,
        Table,
        Table2,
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
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::Code,
            IconName::Database,
            IconName::Eye,
            IconName::FileUp,
            IconName::Files,
            IconName::Folder,
            IconName::KeyRound,
            IconName::Link,
            IconName::ListTree,
            IconName::Plus,
            IconName::RefreshCw,
            IconName::SquareFunction,
            IconName::SquareTerminal,
            IconName::Star,
            IconName::Table,
            IconName::Table2,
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
