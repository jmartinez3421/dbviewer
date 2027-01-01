//! Raíz de composición.
//!
//! `dbv-ui [motor://usuario@servidor:puerto/base]`, con la contraseña en
//! `DBV_PASSWORD`. Sin dirección usa el motor simulado.

use std::{process::ExitCode, sync::Arc};

use dbv_app::tab::Tab;
use dbv_core::{
    connector::{Credentials, Target},
    results::{Limits, ResultStore},
};
use dbv_driver_mock::{MockConnector, Profile};
use dbv_sql as _;
use dbv_storage::spill::EncryptedSpills;
use dbv_transport as _;
use dbv_ui::{
    connection::{self, Connection},
    query::{self, QueryView},
};
use gpui_kit::{AppContext as _, TaskExt as _, WindowOptions};

fn connection() -> Result<Connection, String> {
    match std::env::args().nth(1) {
        Some(address) => {
            let password = std::env::var("DBV_PASSWORD").unwrap_or_default();
            connection::parse(&address, &password)
        }
        None => Ok(Connection {
            connector: Arc::new(MockConnector::new(Profile::Relational)),
            target: Target::default(),
            credentials: Credentials::default(),
        }),
    }
}

fn main() -> ExitCode {
    let connection = match connection() {
        Ok(connection) => connection,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = tokio::runtime::Runtime::new().expect("no se pudieron crear los hilos");
    let spills = EncryptedSpills::new(std::env::temp_dir(), EncryptedSpills::DEFAULT_LIMIT);
    let store = Arc::new(ResultStore::new(Limits::default(), Box::new(spills)));
    let text = match connection.connector.id() {
        "mock" => "rows 1000000",
        _ => "select 1",
    };
    let tab = Tab::open(
        runtime.handle(),
        connection.connector,
        connection.target,
        connection.credentials,
        store,
    );
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            query::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| QueryView::new(tab, text, window, cx))
            })
            .detach_and_log_err(cx);
        });
    ExitCode::SUCCESS
}
