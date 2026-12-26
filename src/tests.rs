use crate::{
    CsvFile, CsvFormat, Error, Field, InputFile, Loader, Mode, RunFailed, SqlLoader,
    SqlLoaderConfig, SqlLoaderServiceProvider, Table, csv::read_headers, row,
};
use laravel::{
    foundation::ApplicationBuilder,
    process::{self, Invocation},
    storage,
    testing::prelude::*,
    time::{ExactDuration, civil},
};
use laravel_oracle::{OracleConfig, OracleServiceProvider, schema::ColumnInfo};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, time::Duration};

const DATA: &str = "tests/fixtures/data";

#[derive(Deserialize)]
struct Reference {
    columns: Vec<Column>,
    loaders: BTreeMap<String, Load>,
    csv: String,
    headers: Vec<Headers>,
}
#[derive(Deserialize)]
struct Column {
    name: String,
    r#type: String,
    nullable: bool,
    default: Option<String>,
    length: u64,
}
#[derive(Deserialize)]
struct Load {
    control: String,
    command: String,
}
#[derive(Deserialize)]
struct Headers {
    content: String,
    headers: Vec<String>,
}

fn php() -> Reference {
    serde_json::from_str(include_str!("../tests/fixtures/php.json")).unwrap()
}

fn columns() -> Vec<ColumnInfo> {
    php()
        .columns
        .into_iter()
        .map(|c| ColumnInfo {
            name: c.name,
            type_name: c.r#type.clone(),
            data_type: c.r#type,
            collation: None,
            nullable: c.nullable,
            default: c.default,
            auto_increment: false,
            comment: None,
            generation: None,
            length: c.length,
            precision: 0,
            scale: 0,
            invisible: false,
        })
        .collect()
}

fn oracle(username: &str) -> OracleConfig {
    OracleConfig {
        username: username.into(),
        password: "secret".into(),
        host: "db.test".into(),
        port: 1521,
        service_name: "XE".into(),
        ..OracleConfig::default()
    }
}

fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("SQL_LOADER_CONNECTION", "oracle"),
            ("SQL_LOADER_PATH", "/usr/local/bin/sqlldr"),
            ("SQL_LOADER_DISK", "local"),
            ("SQL_LOADER_CHARACTERSET", "AL32UTF8"),
        ])
        .with_providers(|providers| {
            providers.add(OracleServiceProvider);
            providers.add(SqlLoaderServiceProvider);
        })
        .with_config(|config, _| {
            config.set(oracle("app"));
            let connections = &mut config.section_mut::<SqlLoaderConfig>().connections;
            connections.insert("backup".into(), oracle("backup"));
            connections.insert(
                "prefix".into(),
                OracleConfig {
                    password: "p@s's".into(),
                    prefix: "t_".into(),
                    prefix_schema: "sales".into(),
                    ..oracle("app")
                },
            );
            connections.insert(
                "tns".into(),
                OracleConfig {
                    tns: "SALES".into(),
                    ..oracle("app")
                },
            );
        })
}

fn create() -> Application {
    configure().create()
}

async fn make() -> Loader {
    laravel::resolve::<SqlLoader>().await.unwrap().make()
}

#[laravel::test(app = create)]
async fn control_files_and_commands_match_php(_app: Application) {
    let _disk = storage::fake("local").unwrap();
    let reference = php();
    let work = tempfile::tempdir().unwrap();
    let every = work.path().join("every.csv");
    fs::write(
        &every,
        "ID,Name,is_active,IS_ADMIN,flag,code,born,created_at,updated_at,zoned_at,\"odd col\"\n",
    )
    .unwrap();
    let every = every.to_str().unwrap();
    let users = format!("{DATA}/users.dat");
    let detailed = InputFile {
        bad_file: Some("users.bad".into()),
        discard_file: Some("users.dis".into()),
        discard_max: Some(1),
        os_file_proc_clause: Some("fix 80".into()),
        ..InputFile::new(&users)
    };
    let data = vec![
        row!["John", 1],
        row!["Jim, K", 2],
        row!["a\"b", None::<String>],
        row!["x y", true],
        row!["back\\slash", false],
        row!["q\\\"x\"y", 1.5],
        row!["line\nbreak", "tab\t"],
        row!["", "é"],
    ];
    let make = async || make().await;
    let cases = [
        (
            "basic",
            make()
                .await
                .options(["skip=1", "load=2"])
                .in_file(&users)
                .into_table("users", ["id", "name", "email"]),
        ),
        (
            "files",
            make()
                .await
                .in_file_with(detailed)
                .in_file(format!("{DATA}/roles.dat"))
                .into_table("users", ["id"])
                .into_table("app.roles", ["name", "slug"]),
        ),
        (
            "begin data",
            make()
                .await
                .mode(Mode::Truncate)
                .begin_data(data)
                .into_table("users", ["name", "id"]),
        ),
        (
            "headers",
            make()
                .await
                .options(["load=2"])
                .in_file(every)
                .with_headers()
                .into_table("users", []),
        ),
        (
            "wildcard",
            make()
                .await
                .in_file(format!("{DATA}/wildcard/*.dat"))
                .with_headers()
                .into_table("users", []),
        ),
        (
            "constants",
            make()
                .await
                .in_file(&users)
                .with_headers()
                .date_format("YYYY-MM-DD")
                .constants([
                    "created_by CONSTANT 1",
                    "updated_at EXPRESSION \"current_timestamp(3)\"",
                ])
                .into_table("users", []),
        ),
        (
            "insert",
            make()
                .await
                .mode(Mode::Insert)
                .characterset("WE8ISO8859P1")
                .in_file("*")
                .into_table("users", ["id"]),
        ),
        (
            "replace",
            make()
                .await
                .mode(Mode::Replace)
                .characterset("")
                .in_file("*")
                .into_table("users", []),
        ),
        (
            "table options",
            make()
                .await
                .in_file("*")
                .into_table_with("users", ["id"], |table| {
                    *table = Table {
                        name: table.name.clone(),
                        columns: table.columns.clone(),
                        format_options: vec!["DATE FORMAT \"YYYY\"".into()],
                        when: Some("id > '0'".into()),
                        csv: true,
                        without_embedded: true,
                        ..Table::default()
                    };
                })
                .into_table_with("users", ["id"], |table| {
                    table.terminated_by = Some("|".into());
                    table.enclosed_by = None;
                    table.csv = true;
                })
                .into_table_with("users", ["id"], |table| {
                    table.terminated_by = None;
                    table.enclosed_by = None;
                }),
        ),
        (
            "backup",
            make()
                .await
                .connection("backup")
                .in_file("*")
                .into_table("users", ["id"]),
        ),
    ];
    assert_eq!(cases.len(), reference.loaders.len());
    for (name, loader) in cases {
        let processes = process::fake();
        let mut loader = loader.control_file_name("load");
        loader.columns = Some(columns());
        loader.execute().await.unwrap();

        let disk = storage::disk("local").unwrap();
        let root = disk.path("").unwrap().unwrap();
        let root = root.to_str().unwrap().trim_end_matches('/').to_owned();
        let clean = |text: &str| {
            text.replace(&root, "{work}/disk")
                .replace(work.path().to_str().unwrap(), "{work}")
                .replace(DATA, "{data}")
        };
        let control = disk.get("load.ctl").await.unwrap();
        let expected = &reference.loaders[name];
        assert_eq!(
            clean(std::str::from_utf8(&control).unwrap()),
            expected.control,
            "{name}"
        );
        let ran = processes.ran();
        assert_eq!(clean(&line(&ran[0])), expected.command, "{name}");
        assert_eq!(
            ran[0].timeout(),
            Some(ExactDuration::from(Duration::from_secs(3600)))
        );
    }
}

fn line(process: &Invocation) -> String {
    std::iter::once(process.program())
        .chain(process.arguments().iter().map(|a| a.as_os_str()))
        .map(|part| part.to_str().unwrap())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn csv_matches_php() {
    let reference = php();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("new/out.csv");
    CsvFile::create(&path)
        .unwrap()
        .headers(["id", "full name"])
        .unwrap()
        .headers(["ignored"])
        .unwrap()
        .insert([
            row![1, "John Doe"],
            row![2, "Jane\" Doe"],
            row![3, None::<i32>],
            row![4, "a\\\"b\"c"],
            row![5, "cr\rlf\n"],
            row![6, " lead"],
            row![7, 0.1],
            row![8, "plain"],
        ])
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), reference.csv);
    for case in reference.headers {
        let headers = read_headers(case.content.as_bytes()).unwrap();
        assert_eq!(headers, case.headers, "{:?}", case.content);
    }

    let mut csv = CsvFile::append_to(&path).unwrap();
    let at = civil::date(2026, 1, 2).at(3, 4, 5, 0);
    csv.headers(["skipped"]).unwrap();
    let semicolons = CsvFormat {
        separator: ';',
        eol: "\r\n".into(),
        ..CsvFormat::default()
    };
    csv.append_with(&semicolons, row!["a;b", "c,d", at, at.date(), 1e20])
        .unwrap();
    assert!(csv.get().unwrap().ends_with(
        "8,plain\n\"a;b\";c,d;\"2026-01-02 03:04:05\";2026-01-02;100000000000000000000\r\n"
    ));
    assert_eq!(Field::from(Some(true)), Field::from("1"));
}

#[laravel::test(app = create)]
async fn invalid_loads_stop_before_sql_loader(_app: Application) {
    let processes = process::fake();
    let users = format!("{DATA}/users.dat");
    for (expected, mut loader) in [
        (
            "file [file.dat] does not exist",
            make().await.in_file("file.dat").into_table("users", ["id"]),
        ),
        ("at least one table", make().await.in_file("*")),
        (
            "an input file is required",
            make().await.into_table("users", ["id"]),
        ),
        (
            "with_headers needs an input file",
            make()
                .await
                .begin_data([row![1]])
                .with_headers()
                .into_table("users", []),
        ),
        (
            "no file matches",
            make()
                .await
                .in_file(format!("{DATA}/none-*.csv"))
                .with_headers()
                .into_table("users", []),
        ),
        (
            "connection [other]",
            make()
                .await
                .connection("other")
                .in_file(&users)
                .into_table("users", ["id"]),
        ),
    ] {
        for _ in 0..2 {
            let error = loader.execute().await.unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
            assert!(error.is::<Error>());
        }
        assert!(!loader.successful());
        assert_eq!(
            loader.result().unwrap_err().downcast_ref::<Error>(),
            Some(&Error::NotExecuted)
        );
    }
    processes.assert_nothing_ran();
}

#[laravel::test]
async fn connections_prefixes_and_passwords() {
    let app = configure()
        .with_envs([
            ("SQL_LOADER_PATH", "sqlldr"),
            ("SQL_LOADER_CONNECTION", "main"),
        ])
        .with_config(|config, _| {
            config.section_mut::<SqlLoaderConfig>().characterset = None;
        })
        .create();
    app.scope(check_connections).await;
}

async fn check_connections() {
    let _disk = storage::fake("local").unwrap();
    let processes = process::fake();
    make()
        .await
        .in_file("*")
        .into_table("users", ["id"])
        .execute()
        .await
        .unwrap();
    make()
        .await
        .connection("tns")
        .in_file("*")
        .into_table("users", ["id"])
        .execute()
        .await
        .unwrap();
    let mut loader = make()
        .await
        .connection("prefix")
        .in_file("*")
        .into_table("users", ["id"])
        .into_table("hr.users", ["id"]);
    loader.execute().await.unwrap();
    let control = loader.control_file().await.unwrap();
    for expected in [
        "LOAD DATA\n\nINFILE *",
        r#"INTO TABLE "SALES"."T_USERS""#,
        r#"INTO TABLE "HR"."T_USERS""#,
    ] {
        assert!(control.contains(expected), "{expected}\n{control}");
    }
    let users: Vec<_> = processes
        .ran()
        .iter()
        .map(|p| p.arguments()[0].to_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        users,
        [
            "userid=app/secret@db.test:1521/XE",
            "userid=app/secret@SALES",
            r#"userid=app/"p@s's"@db.test:1521/XE"#
        ]
    );
    let debug = loader.debug().await.unwrap();
    assert!(!debug.contains("p@s's"));
    assert!(debug.contains("sqlldr userid=app/***@db.test:1521/XE control="));
    assert!(debug.contains("Exit Code: 0"));
}

#[laravel::test(app = create)]
async fn process_errors_hide_the_password(_app: Application) {
    let _disk = storage::fake("local").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("in.csv");
    fs::write(&input, "1\n").unwrap();
    for connection in ["oracle", "prefix"] {
        let _processes = process::fake().with("*", process::result().timed_out());
        let error = make()
            .await
            .connection(connection)
            .in_file(input.to_str().unwrap())
            .into_table("users", ["id"])
            .delete_files_after_run()
            .execute()
            .await
            .unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(error.downcast_ref::<RunFailed>().unwrap().timed_out());
        assert!(shown.contains("/***@"), "{shown}");
        assert!(
            !shown.contains("secret") && !shown.contains("p@s"),
            "{shown}"
        );
        assert!(input.exists());
    }
}

const DATA_FILES: [&str; 4] = ["in.bad", "in.csv", "in.dis", "part-1.csv"];

#[laravel::test(app = create)]
async fn deletes_files_after_a_successful_run(_app: Application) {
    check_deleted_files(0, &["part-1.csv"]).await;
}

#[laravel::test(app = create)]
async fn keeps_data_files_after_a_failed_run(_app: Application) {
    check_deleted_files(1, &DATA_FILES).await;
}

#[laravel::test(app = create)]
async fn keeps_data_files_when_rows_are_rejected(_app: Application) {
    check_deleted_files(2, &DATA_FILES).await;
}

async fn check_deleted_files(code: i32, expected: &[&str]) {
    let _disk = storage::fake("local").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name).to_str().unwrap().to_owned();
    for name in ["in.csv", "part-1.csv"] {
        fs::write(path(name), "1\n").unwrap();
    }
    let written = ["load.log", "in.bad", "in.dis"].map(|name| (path(name), name));
    let _processes = process::fake().with("*", move |_: &Invocation| {
        for (path, contents) in &written {
            fs::write(path, contents).unwrap();
        }
        process::result()
            .output("out")
            .error_output("err")
            .exit_code(code)
    });
    let mut loader = make()
        .await
        .in_file_with(InputFile {
            bad_file: Some(path("in.bad")),
            discard_file: Some(path("in.dis")),
            ..InputFile::new(path("in.csv"))
        })
        .in_file(path("part-*.csv"))
        .control_file_name("load")
        .logs_to(path("load.log"))
        .into_table("users", ["id"])
        .delete_files_after_run();
    assert_eq!(loader.logs(), "No log file available");
    assert_eq!(loader.output(), "No output available");
    assert_eq!(loader.error_output(), "No error output available");

    assert_eq!(loader.execute().await.unwrap().exit_code(), Some(code));
    assert_eq!(loader.successful(), code == 0);
    assert_eq!(loader.logs(), "load.log");
    assert_eq!(loader.output(), "out");
    assert_eq!(loader.error_output(), "err");
    let mut left: Vec<_> = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, expected, "exit code {code}");
    let disk = storage::disk("local").unwrap();
    assert!(!disk.exists("load.ctl").await.unwrap());
}

#[test]
fn passwords_are_quoted() {
    for (password, expected) in [
        ("", ""),
        ("Oracle_1$#", "Oracle_1$#"),
        ("123secret", r#""123secret""#),
        ("a=b", r#""a=b""#),
        ("p@s/s w'd", r#""p@s/s w'd""#),
        (r"a\b", r#""a\b""#),
        (r"a\b\\", r#""a\b\\\\""#),
        (r"a\'b", r#""a\\'b""#),
        (r#""p@ss""#, r#""p@ss""#),
    ] {
        let config = OracleConfig {
            password: password.into(),
            ..oracle("app")
        };
        assert_eq!(
            crate::loader::user_id(&config),
            format!("app/{expected}@db.test:1521/XE")
        );
    }
}

#[laravel::test(app = create)]
async fn log_paths_match_sql_loader(_app: Application) {
    let _disk = storage::fake("local").unwrap();
    let processes = process::fake();
    let last = || {
        let ran = processes.ran();
        ran.last().unwrap().arguments()[2]
            .to_str()
            .unwrap()
            .to_owned()
    };
    for (path, expected) in [
        ("/tmp/v1.2/users", "/tmp/v1.2/users.log"),
        ("/tmp/users.txt", "/tmp/users.txt"),
        ("/tmp/users.", "/tmp/users."),
        ("/tmp/my logs/a.log", "'/tmp/my logs/a.log'"),
        ("/tmp/it's.log", "\"/tmp/it's.log\""),
        ("/tmp/it's \"q\".log", "\"/tmp/it's \"\"q\"\".log\""),
        (r"/tmp/a\b.log", r"/tmp/a\\b.log"),
        ("/dev/null", "/dev/null"),
    ] {
        let mut loader = make()
            .await
            .in_file("*")
            .logs_to(path)
            .into_table("users", ["id"]);
        for _ in 0..2 {
            loader.execute().await.unwrap();
            assert_eq!(last(), format!("log={expected}"));
        }
    }

    let mut loader = make()
        .await
        .in_file("*")
        .control_file_name("load")
        .logs_to("")
        .into_table("users", ["id"]);
    loader.execute().await.unwrap();
    assert!(last().ends_with("load.log"), "{}", last());

    let mut loader = make()
        .await
        .in_file("*")
        .logs_to("/dev/null")
        .into_table("users", ["id"])
        .delete_files_after_run();
    loader.execute().await.unwrap();
    assert_eq!(loader.logs(), "No log file available");
    assert!(std::path::Path::new("/dev/null").exists());
}
