//! These tests need Oracle and SQL*Loader. Set `ORACLE_TEST_USERNAME`,
//! `ORACLE_TEST_PASSWORD`, `ORACLE_TEST_ALT_USERNAME`, `ORACLE_TEST_ALT_PASSWORD`,
//! `DB_HOST`, `DB_PORT`, `DB_SERVICE_NAME` and `SQL_LOADER_PATH`.

use super::*;
use laravel::testing::prelude::*;
use laravel_oracle::{OracleConfig, Row};
use laravel_sql_loader::{InputFile, SqlLoaderConfig};
use std::{env, fs};

fn live() -> Option<Application> {
    let (Ok(username), Ok(password)) = (
        env::var("ORACLE_TEST_USERNAME"),
        env::var("ORACLE_TEST_PASSWORD"),
    ) else {
        eprintln!("skipped: set ORACLE_TEST_USERNAME and ORACLE_TEST_PASSWORD");
        return None;
    };
    let app = configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_HOST", env::var("DB_HOST").unwrap()),
            ("DB_PORT", env::var("DB_PORT").unwrap()),
            ("DB_SERVICE_NAME", env::var("DB_SERVICE_NAME").unwrap()),
            ("DB_USERNAME", username),
            ("DB_PASSWORD", password),
            ("SQL_LOADER_PATH", env::var("SQL_LOADER_PATH").unwrap()),
            ("OCI_LIB_DIR", env::var("OCI_LIB_DIR").unwrap_or_default()),
        ])
        .with_config(|config, _| {
            let backup = OracleConfig {
                username: env::var("ORACLE_TEST_ALT_USERNAME").unwrap(),
                password: env::var("ORACLE_TEST_ALT_PASSWORD").unwrap(),
                ..config.section::<OracleConfig>().clone()
            };
            config
                .section_mut::<SqlLoaderConfig>()
                .connections
                .insert("backup".into(), backup);
        })
        .create();
    Some(app)
}

#[laravel::test]
async fn live_import_route() {
    let Some(app) = live() else { return };
    for _ in 0..2 {
        app.post("/api/employees/import")
            .await
            .assert_ok()
            .assert_json(serde_json::json!(2));
    }
}

#[laravel::test]
async fn live_loads() {
    let Some(app) = live() else { return };
    app.scope(loads).await;
}

async fn rows(oracle: &Oracle, sql: &'static str) -> Vec<Vec<Option<String>>> {
    oracle
        .run(move |db| {
            db.select::<Row>(sql, &[])?
                .iter()
                .map(|row| (0..4).map(|i| row.at(i)).collect())
                .collect()
        })
        .await
        .unwrap()
}

async fn loads() {
    let _disk = storage::fake("local").unwrap();
    let oracle = laravel::resolve::<Oracle>().await.unwrap();
    let loader = laravel::resolve::<SqlLoader>().await.unwrap();
    let config = laravel::config();
    let backup = Oracle::new(config.section::<SqlLoaderConfig>().connections["backup"].clone());
    const DDL: &str = "create table rs_loads (name varchar2(255) not null, dept_id number(10),
        is_active char(1) default '1' not null, created_at timestamp(0), source varchar2(20))";
    const SELECT: &str = "select name, to_char(dept_id), is_active,
        to_char(created_at, 'YYYY-MM-DD HH24:MI:SS') || source from rs_loads order by dept_id";
    for connection in [&*oracle, &backup] {
        connection
            .run(|db| {
                db.schema().drop_if_exists("rs_loads")?;
                db.execute(DDL, &[])
            })
            .await
            .unwrap();
    }

    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name).to_str().unwrap().to_owned();
    CsvFile::create(path("one.csv"))
        .unwrap()
        .headers(["NAME", "phone", "dept_id", "is_active", "created_at"])
        .unwrap()
        .insert([
            row!["Zoë, \"Z\"", "x", 1, None::<String>, "2026-01-02 03:04:05"],
            row!["Two", "x", 2, "0", None::<String>],
        ])
        .unwrap();

    // Defaults for empty booleans, FILLER, dates, Unicode and constants.
    let mut load = loader
        .make()
        .in_file(path("one.csv"))
        .with_headers()
        .date_format("YYYY-MM-DD HH24:MI:SS")
        .constants(["source CONSTANT 'csv'"])
        .into_table("rs_loads", []);
    load.execute().await.unwrap();
    assert!(load.successful(), "{} {}", load.output(), load.logs());
    assert!(load.logs().contains("2 Rows successfully loaded"));
    let text = |values: [&str; 4]| values.map(|v| Some(v.to_owned())).to_vec();
    assert_eq!(
        rows(&oracle, SELECT).await,
        [
            text(["Zoë, \"Z\"", "1", "1", "2026-01-02 03:04:05csv"]),
            text(["Two", "2", "0", "csv"]),
        ]
    );

    // A rejected row exits with 2 and keeps the good row. The data files stay.
    fs::write(path("bad.csv"), "Three,3\nBad,abc\n").unwrap();
    let mut load = loader
        .make()
        .in_file_with(InputFile {
            bad_file: Some(path("bad.bad")),
            ..InputFile::new(path("bad.csv"))
        })
        .into_table("rs_loads", ["name", "dept_id"])
        .delete_files_after_run();
    assert_eq!(load.execute().await.unwrap().exit_code(), Some(2));
    assert!(!load.successful());
    assert!(load.logs().contains("ORA-01722"), "{}", load.logs());
    assert!(directory.path().join("bad.csv").exists());
    assert!(directory.path().join("bad.bad").exists());
    assert_eq!(rows(&oracle, SELECT).await.len(), 3);

    // Insert fails when the table has rows and keeps them.
    fs::write(path("kept.csv"), "Four,4\n").unwrap();
    let mut load = loader
        .make()
        .mode(Mode::Insert)
        .in_file(path("kept.csv"))
        .into_table("rs_loads", ["name", "dept_id"])
        .delete_files_after_run();
    load.execute().await.unwrap();
    assert!(!load.successful());
    let messages = load.logs() + &load.output() + &load.error_output();
    assert!(messages.contains("SQL*Loader-601"), "{messages}");
    assert!(directory.path().join("kept.csv").exists());
    assert_eq!(rows(&oracle, SELECT).await.len(), 3);

    // Truncate replaces them. Rows can come from the control file.
    let mut load = loader
        .make()
        .mode(Mode::Truncate)
        .begin_data([row!["Jim, K", 4], row!["Joe", 5]])
        .into_table("rs_loads", ["name", "dept_id"]);
    load.execute().await.unwrap();
    assert!(load.successful(), "{} {}", load.output(), load.logs());
    let names: Vec<_> = rows(&oracle, SELECT)
        .await
        .into_iter()
        .map(|row| row[0].clone().unwrap())
        .collect();
    assert_eq!(names, ["Jim, K", "Joe"]);

    // Insert loads into an empty table. The first of several files has the
    // headers, the other connection's password needs quoting and so does the
    // log path.
    fs::create_dir(path("my \\ \"it's\" \\\"logs")).unwrap();
    fs::write(path("part-1.csv"), "name,dept_id\nA,1\n").unwrap();
    fs::write(path("part-2.csv"), "B,2\n").unwrap();
    let mut load = loader
        .make()
        .connection("backup")
        .mode(Mode::Insert)
        .logs_to(path("my \\ \"it's\" \\\"logs/load"))
        .in_file(path("part-*.csv"))
        .with_headers()
        .into_table("rs_loads", []);
    load.execute().await.unwrap();
    let logs = load.logs();
    assert!(
        directory
            .path()
            .join("my \\ \"it's\" \\\"logs/load.log")
            .exists()
    );
    assert!(load.successful(), "{} {logs}", load.output());
    assert_eq!(rows(&backup, SELECT).await.len(), 2, "{logs}");
    assert_eq!(rows(&oracle, SELECT).await.len(), 2);

    for connection in [&*oracle, &backup] {
        connection
            .run(|db| {
                assert_eq!(db.table("rs_loads").count()?, 2);
                db.schema().drop_if_exists("rs_loads")
            })
            .await
            .unwrap();
    }
}
