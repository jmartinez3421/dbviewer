use std::time::Duration;

use dbv_core::connector::{Credentials, Target};
use dbv_driver_mock::{
    MockConnector, Profile,
    conformance::{self, Harness, Queries},
};

fn harness(profile: Profile, latency: Duration) -> Harness {
    Harness {
        connector: Box::new(MockConnector::new(profile).with_latency(latency)),
        target: Target::default(),
        credentials: Credentials::default(),
        queries: Queries {
            rows: |n| format!("rows {n}"),
            slow: "sleep 60000".into(),
            invalid: "no existe".into(),
            lose_connection: "die".into(),
        },
    }
}

#[tokio::test(start_paused = true)]
async fn relational_profile_conforms() {
    conformance::run(&harness(Profile::Relational, Duration::ZERO)).await;
    conformance::run(&harness(Profile::Relational, Duration::from_millis(50))).await;
}

#[tokio::test(start_paused = true)]
async fn document_profile_conforms() {
    conformance::run(&harness(Profile::Document, Duration::ZERO)).await;
    conformance::run(&harness(Profile::Document, Duration::from_millis(50))).await;
}
