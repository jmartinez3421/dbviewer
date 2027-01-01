//! Avisos de versiones nuevas, desde la ventana principal.

mod common;
#[path = "../../dbv-update/tests/common/mod.rs"]
mod site;

use std::sync::Arc;

use common::Fixture;
use dbv_app::connections::Connections;
use dbv_core::results::Limits;
use dbv_driver_mock::memory::MemorySecrets;
use dbv_storage::workspace::Workspace;
use dbv_ui::{
    shell::{self, Shell},
    update::{FIRST_CHECK, Updater},
};
use gpui_kit::{AppContext as _, Entity, TestAppContext};
use site::{Site, application, disk, installed, version};
use tempfile::TempDir;

/// La ventana de una versión 0.1.0 instalada en una carpeta.
fn open<'a>(cx: &'a mut TestAppContext, site: &Site) -> (Fixture<'a>, Entity<Updater>, TempDir) {
    let home = tempfile::tempdir().unwrap();
    let bundle = application(home.path(), "0.1.0");
    let feed = site.feed.clone();
    let mut opened = None;
    let fixture = common::open(cx, |runtime, window, cx| {
        let workspace = Arc::new(Workspace::in_memory());
        let connections = Connections::new(
            runtime.clone(),
            Vec::new(),
            workspace.clone(),
            Arc::<MemorySecrets>::default(),
            workspace,
            common::results(Limits::default()),
        );
        let updater = cx.new(|cx| Updater::new(runtime.clone(), bundle, feed, "0.1.0", cx));
        opened = Some(updater.clone());
        let shell = cx.new(|cx| Shell::new(connections, None, cx));
        shell.update(cx, |shell, cx| shell.show_updates(updater, cx));
        shell::guard(&shell, window, cx);
        shell
    });
    (fixture, opened.unwrap(), home)
}

fn check_now(f: &mut Fixture<'_>, updater: &Entity<Updater>) {
    f.update(|_, cx| updater.update(cx, |updater, cx| updater.check_now(cx)));
}

#[gpui_kit::test]
fn a_new_version_is_announced_and_can_wait(cx: &mut TestAppContext) {
    let site = Site::new();
    site.publish(version("0.2.0"), b"disco");
    let (mut f, updater, _home) = open(cx, &site);
    assert!(!f.exists("update"));
    f.advance(FIRST_CHECK);
    f.wait("el aviso", |f| f.exists("update-accept"));
    assert_eq!(f.label("update"), "Ferroquery 0.2.0 está disponible.");
    f.click("update-close");
    assert!(!f.exists("update"));

    check_now(&mut f, &updater);
    f.wait("el aviso", |f| f.exists("update-accept"));
}

#[gpui_kit::test]
fn a_search_always_answers(cx: &mut TestAppContext) {
    let site = Site::new();
    let (mut f, updater, _home) = open(cx, &site);
    check_now(&mut f, &updater);
    f.wait("el error", |f| f.label("update").contains("internet"));
    f.click("update-close");

    site.publish(version("0.1.0"), b"disco");
    check_now(&mut f, &updater);
    let latest = "Tienes la última versión, la 0.1.0.";
    f.wait("la respuesta", |f| f.label("update") == latest);
}

#[gpui_kit::test]
fn a_damaged_download_is_explained(cx: &mut TestAppContext) {
    let site = Site::new();
    site.publish(version("0.2.0"), b"disco");
    let (mut f, updater, home) = open(cx, &site);
    let installer = site.folder.path().join("download/v0.2.0/Ferroquery.dmg");
    std::fs::write(installer, b"otro!").unwrap();
    check_now(&mut f, &updater);
    f.wait("el aviso", |f| f.exists("update-accept"));
    f.click("update-accept");
    f.wait("el error", |f| f.label("update").contains("no coincide"));
    assert!(f.exists("update-manual"));
    assert_eq!(installed(home.path()), "0.1.0");
}

#[gpui_kit::test]
#[cfg_attr(not(target_os = "macos"), ignore = "necesita hdiutil y ditto")]
fn a_downloaded_version_is_installed_on_exit(cx: &mut TestAppContext) {
    let site = Site::new();
    site.publish(version("0.2.0"), &disk("0.2.0"));
    let (mut f, updater, home) = open(cx, &site);
    check_now(&mut f, &updater);
    f.wait("el aviso", |f| f.exists("update-accept"));
    f.click("update-accept");
    f.wait("la descarga", |f| f.exists("update-restart"));
    assert_eq!(installed(home.path()), "0.1.0");
    f.app().quit();
    assert_eq!(installed(home.path()), "0.2.0");
}
