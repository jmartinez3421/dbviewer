//! Publica versiones en una carpeta y actualiza una aplicación de mentira.

mod common;

use std::{fs, path::Path};

use common::{Site, application, disk, installed, version};
use dbv_update::{Bundle, Signer};

fn files(folder: &Path) -> usize {
    fs::read_dir(folder).unwrap().count()
}

#[test]
fn only_a_packaged_program_can_be_updated() {
    let program = Path::new("/Applications/Ferroquery.app/Contents/MacOS/Ferroquery");
    assert!(Bundle::containing(program).is_some());
    assert!(Bundle::containing(Path::new("/a/target/release/dbv-ui")).is_none());
}

#[tokio::test]
async fn only_later_versions_are_offered() {
    let site = Site::new();
    assert!(site.feed.newer_than(version("0.1.0")).await.is_err());
    let release = site.publish(version("0.10.0"), b"disco");
    let found = site.feed.newer_than(version("0.9.0")).await.unwrap();
    assert_eq!(found, Some(release));
    for current in ["0.10.0", "0.11.0"] {
        let found = site.feed.newer_than(version(current)).await.unwrap();
        assert_eq!(found, None);
    }
}

#[tokio::test]
async fn a_release_signed_by_someone_else_is_rejected() {
    let mut site = Site::new();
    site.publish(version("0.2.0"), b"disco");
    site.feed.public_key = Signer::generate().unwrap().0.public_key().to_vec();
    let error = site.feed.newer_than(version("0.1.0")).await.unwrap_err();
    assert!(error.0.contains("firma"), "{error}");
}

#[tokio::test]
async fn a_changed_installer_is_not_installed() {
    let site = Site::new();
    let release = site.publish(version("0.2.0"), b"disco");
    site.publish(version("0.2.0"), b"otro!");
    let home = tempfile::tempdir().unwrap();
    let bundle = application(home.path(), "0.1.0");
    let error = bundle
        .stage(&site.feed, &release, |_| {})
        .await
        .unwrap_err();
    assert!(error.0.contains("no coincide"), "{error}");
    assert_eq!(installed(home.path()), "0.1.0");
    assert_eq!(files(home.path()), 1);
}

#[tokio::test]
#[cfg_attr(not(target_os = "macos"), ignore = "necesita hdiutil y ditto")]
async fn the_new_version_replaces_the_installed_one() {
    let site = Site::new();
    let release = site.publish(version("0.2.0"), &disk("0.2.0"));
    let home = tempfile::tempdir().unwrap();
    let bundle = application(home.path(), "0.1.0");
    let staged = bundle.stage(&site.feed, &release, |_| {}).await.unwrap();
    assert_eq!(installed(home.path()), "0.1.0");
    staged.install().unwrap();
    assert_eq!(installed(home.path()), "0.2.0");
    drop(staged);
    assert_eq!(files(home.path()), 1);
}

#[tokio::test]
#[cfg_attr(not(target_os = "macos"), ignore = "necesita hdiutil y ditto")]
async fn a_version_that_does_not_start_is_not_installed() {
    let site = Site::new();
    let release = site.publish(version("0.2.0"), &disk("0.3.0"));
    let home = tempfile::tempdir().unwrap();
    let bundle = application(home.path(), "0.1.0");
    let error = bundle
        .stage(&site.feed, &release, |_| {})
        .await
        .unwrap_err();
    assert!(error.0.contains("no funciona"), "{error}");
    assert_eq!(installed(home.path()), "0.1.0");
    assert_eq!(files(home.path()), 1);
}
