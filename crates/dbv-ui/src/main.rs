//! Raíz de composición.
//!
//! - `dbv-ui` abre la lista de conexiones guardadas.
//! - `dbv-ui --version` dice la versión y termina: así comprueba una actualización que
//!   la nueva funciona.
//! - `dbv-ui motor://usuario@servidor:puerto/base` abre una consulta sin guardar
//!   nada, con la contraseña en `DBV_PASSWORD`.
//! - `dbv-ui mock` abre una consulta con el motor simulado.

use std::{process::ExitCode, sync::Arc};

use dbv_app::{connections::Connections, tab::Tab};
use dbv_core::settings::SettingStore as _;
use dbv_core::{
    connector::{Credentials, Target},
    results::{Limits, ResultStore},
};
use dbv_driver_mock::{MockConnector, Profile};
use dbv_driver_mongodb::MongoConnector;
use dbv_driver_mysql::MySqlConnector;
use dbv_driver_postgres::PostgresConnector;
use dbv_driver_redis::RedisConnector;
use dbv_driver_sqlserver::SqlServerConnector;
use dbv_sql as _;
use dbv_storage::{
    dbeaver::DBeaver, files::LocalDisk, secrets::SystemSecrets, spill::EncryptedSpills,
    workspace::Workspace,
};
use dbv_transport as _;
use dbv_ui::{
    connection::{self, Connection},
    icons::Icons,
    query::{self, QueryView},
    shell::{self, Quit, Shell},
    style, themes,
    update::{self, CheckForUpdates, Updater},
    workbench,
};
use directories::{ProjectDirs, UserDirs};
use gpui_kit::{
    App, AppContext as _, Menu, MenuItem, QuitMode, TaskExt as _, TitlebarOptions, WindowOptions,
};
use tokio::runtime::Handle;

/// Conexión indicada en la línea de órdenes, si la hay.
fn requested() -> Result<Option<Connection>, String> {
    match std::env::args().nth(1).as_deref() {
        None => Ok(None),
        Some("mock") => Ok(Some(Connection {
            connector: Arc::new(MockConnector::new(Profile::Relational)),
            target: Target::default(),
            credentials: Credentials::default(),
        })),
        Some(address) => {
            let password = std::env::var("DBV_PASSWORD").unwrap_or_default();
            connection::parse(address, &password).map(Some)
        }
    }
}

/// Datos de la aplicación. En macOS están en `~/Library/Application Support/DBViewer`:
/// conserva el nombre anterior para no perder lo que ya estaba guardado.
fn workspace() -> (Workspace, Option<String>) {
    match ProjectDirs::from("", "", "DBViewer") {
        Some(directories) => Workspace::open(&directories.data_dir().join("dbviewer.sqlite")),
        None => {
            let warning = "No se encontró tu carpeta personal. Nada se guardará.";
            (Workspace::in_memory(), Some(warning.into()))
        }
    }
}

fn open_shell(runtime: &Handle, results: Arc<ResultStore>, cx: &mut App) {
    let (workspace, warning) = workspace();
    let theme = workspace.setting(themes::SETTING).ok().flatten();
    let workspace = Arc::new(workspace);
    let connections = Connections::new(
        runtime.clone(),
        vec![
            Arc::new(PostgresConnector),
            Arc::new(MySqlConnector),
            Arc::new(SqlServerConnector),
            Arc::new(MongoConnector),
            Arc::new(RedisConnector),
        ],
        workspace.clone(),
        Arc::new(SystemSecrets::new()),
        workspace,
        results,
    )
    .with_other_app(Arc::new(DBeaver));
    // En la carpeta personal y no en Documentos, para la que macOS pide permiso cada
    // vez que cambia una aplicación sin firma.
    let connections = match UserDirs::new() {
        Some(user) => {
            let home = user.home_dir().join("Ferroquery");
            connections.with_files(Arc::new(LocalDisk::new(home)))
        }
        None => connections,
    };
    let preferences = connections.clone();
    let save = move |id: &str| preferences.save_setting(themes::SETTING, id.to_owned());
    themes::init(theme.as_deref(), save, cx);
    let pending = connections.clone();
    cx.on_app_quit(move |_| pending.flush()).detach();
    let updater = update::installed().map(|(bundle, feed)| {
        cx.new(|cx| Updater::new(runtime.clone(), bundle, feed, update::VERSION, cx))
    });
    let mut items = Vec::new();
    if let Some(updater) = updater.clone() {
        items.push(MenuItem::action("Buscar actualizaciones…", CheckForUpdates));
        items.push(MenuItem::separator());
        cx.on_action(move |_: &CheckForUpdates, cx| {
            updater.update(cx, |updater, cx| updater.check_now(cx));
        });
    }
    items.push(MenuItem::action("Salir de Ferroquery", Quit));
    gpui_kit::open_window(style::window_options(), cx, move |window, cx| {
        let shell = cx.new(|cx| Shell::new(connections, warning, cx));
        if let Some(updater) = updater {
            shell.update(cx, |shell, cx| shell.show_updates(updater, cx));
        }
        shell::guard(&shell, window, cx);
        themes::follow(window, cx);
        shell
    })
    .detach_and_log_err(cx);
    cx.set_menus([Menu::new("Ferroquery").items(items)]);
}

fn open_query(runtime: &Handle, results: Arc<ResultStore>, connection: Connection, cx: &mut App) {
    let text = match connection.connector.id() {
        "mock" => "rows 1000000",
        _ => query::starter(&connection.connector.syntax()),
    };
    let Connection {
        connector,
        target,
        credentials,
    } = connection;
    let tab = Tab::open(runtime, connector, target, credentials, results);
    themes::init(None, |_| {}, cx);
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Ferroquery".into()),
            ..TitlebarOptions::default()
        }),
        ..WindowOptions::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        themes::follow(window, cx);
        cx.new(|cx| QueryView::new(tab, text, window, cx))
    })
    .detach_and_log_err(cx);
}

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("{}", update::VERSION);
        return ExitCode::SUCCESS;
    }
    let requested = match requested() {
        Ok(requested) => requested,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = tokio::runtime::Runtime::new().expect("no se pudieron crear los hilos");
    let handle = runtime.handle().clone();
    let spills = EncryptedSpills::new(std::env::temp_dir(), EncryptedSpills::DEFAULT_LIMIT);
    let results = Arc::new(ResultStore::new(Limits::default(), Box::new(spills)));
    gpui_kit::application().with_assets(Icons).run(move |cx| {
        gpui_kit::init(cx);
        query::init(cx);
        workbench::init(cx);
        // Solo hay una ventana: sin ella no queda nada que hacer.
        cx.set_quit_mode(QuitMode::LastWindowClosed);
        match requested {
            Some(connection) => open_query(&handle, results, connection, cx),
            None => open_shell(&handle, results, cx),
        }
    });
    ExitCode::SUCCESS
}
