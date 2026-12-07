//! The RUNIX server under its own dynamic analysis: no weakness found.

use std::time::Duration;

#[test]
fn the_server_shows_no_weakness_to_the_dynamic_analysis() {
    let data = std::env::temp_dir().join(format!("runix-dast-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let config = runix_api::Config {
        tokens: vec!["dast-test-token-0123456789".to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, runix_api::router(config)).await
            })
    });
    let report =
        runix_security::dast::scan(&address, &runix_security::dast::Options::default()).unwrap();
    assert!(report.pages.len() >= 2, "{report:?}");
    assert_eq!(report.findings, [], "{report:#?}");
}
