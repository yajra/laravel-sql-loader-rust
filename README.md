# SQL*Loader for Laravel for Rust

Load CSV files, or rows from memory, into Oracle with `sqlldr` from [Laravel for Rust](https://github.com/laravel/rust-framework) 0.5. This crate ports [yajra/laravel-sql-loader](https://github.com/yajra/laravel-sql-loader) at [c34713e](https://github.com/yajra/laravel-sql-loader/tree/c34713e8e05cc5802a7e7235c53d61457f6eed1b). It generates the same control files, checked against output recorded from the PHP package.

## Installation

You need Rust 1.99, [Oracle for Laravel in Rust](https://github.com/yajra/laravel-oracle-rust) 0.3 and an [Oracle Instant Client](https://www.oracle.com/database/technologies/instant-client/downloads.html) with its Tools package, which has `sqlldr`.

```sh
cargo add laravel-sql-loader laravel-oracle-rust
```

Register both providers.

```rust
Application::configure().with_providers(|providers| {
    providers.add(laravel_oracle::OracleServiceProvider);
    providers.add(laravel_sql_loader::SqlLoaderServiceProvider);
})
```

| Variable | Default | Setting |
| --- | --- | --- |
| `SQL_LOADER_CONNECTION` | `oracle` | Name of the default connection |
| `SQL_LOADER_PATH` | `/usr/local/bin/sqlldr` | Path to `sqlldr` |
| `SQL_LOADER_DISK` | `local` | Local disk for control files and logs |
| `SQL_LOADER_CHARACTERSET` | `AL32UTF8` | Character set of the data files |

The default connection uses the Oracle provider's `DB_*` settings. Add others, or omit the `CHARACTERSET` clause, in `with_config`.

```rust
.with_config(|config, _| {
    let backup = OracleConfig {
        host: "backup.example.com".into(),
        ..config.section::<OracleConfig>().clone()
    };
    let loader = config.section_mut::<SqlLoaderConfig>();
    loader.connections.insert("backup".into(), backup);
    loader.characterset = None;
})
```

## Quick start

```rust
use laravel::{container::Inject, now, storage};
use laravel_sql_loader::{CsvFile, SqlLoader, row};

async fn import(loader: Inject<SqlLoader>) -> laravel::Result<String> {
    let path = storage::disk("local")?
        .path("employees.csv")?
        .expect("the local disk has paths");
    CsvFile::create(&path)?
        .headers(["name", "dept_id", "created_at"])?
        .insert([
            row!["John Doe", 1, now()],
            row!["Jane Doe", 2, now()],
        ])?;

    let mut load = loader
        .make()
        .in_file(path.to_string_lossy())
        .date_format("YYYY-MM-DD HH24:MI:SS")
        .with_headers()
        .into_table("employees", []);
    load.execute().await?;
    if !load.successful() {
        tracing::error!(logs = load.logs(), "SQL*Loader rejected the import");
        return Err(laravel::abort(422));
    }
    Ok("Loaded".into())
}
```

`execute` returns an error when the load is invalid, `sqlldr` cannot start or the run times out. A nonzero exit is a result. SQL*Loader exits with 2 when it rejects some rows and keeps the others, so check `successful`.

The [example application](examples/employees/src/main.rs) has this route. Set `DB_HOST`, `DB_PORT`, `DB_SERVICE_NAME`, `DB_USERNAME`, `DB_PASSWORD`, `SQL_LOADER_PATH` and `OCI_LIB_DIR`, run `cargo run -p employees -- serve --port 8098` and send `curl -X POST http://127.0.0.1:8098/api/employees/import`. It creates a `sql_loader_employees` table and replaces its rows.

## Building a load

`connection`, `date_format`, `constants` and `with_headers` apply to the `into_table` calls after them.

| Method | Purpose |
| --- | --- |
| `options(["load=1000"])` | Set `sqlldr` options. `with_headers` replaces them with `skip=1`. |
| `in_file(path)`, `in_file_with(InputFile { .. })` | Add a data file. Paths may use `*` and `?`. The second form sets bad and discard files. |
| `begin_data(rows)` | Load rows from the control file instead. |
| `mode(Mode::Truncate)` | `Append` is the default. `Replace`, `Truncate` and `Insert` remove existing rows. |
| `with_headers()` | Use the first record as the field list. |
| `constants(["file_id CONSTANT 1"])` | Add fields that are not in the file. |
| `into_table(table, columns)`, `into_table_with(table, columns, configure)` | Add a table. The second form changes delimiters, `WHEN`, CSV format and date formats. |
| `date_format(format)` | The default is `YYYY-MM-DD"T"HH24:MI:SS."000000Z"`. |
| `characterset(name)`, `connection(name)`, `disk(name)` | Override the configuration for one load. |
| `control_file_name(name)`, `logs_to(path)` | Name the control file and log. |
| `timeout(duration)`, `forever()` | The default is one hour. |
| `delete_files_after_run()` | Delete generated files **and the input files** after `sqlldr` exits. Files matched by a wildcard are kept. |
| `control_file()`, `debug()` | Inspect a load without running it. |
| `result()`, `successful()`, `output()`, `error_output()`, `logs()` | Inspect a finished load. |

`with_headers` compares the headers with the table's columns. Unknown headers become `FILLER`, dates get the `DATE` type and an empty value for a required `CHAR(1)` column loads that column's default, or `0`. With a wildcard, only the first matching file by name should have a header row.

```rust
loader
    .make()
    .begin_data([row!["John", 1], row!["Jim, K", 2]])
    .mode(Mode::Truncate)
    .into_table("employees", ["name", "dept_id"])
    .execute()
    .await?;
```

Paths, columns, constants and other clauses are written to the control file as given. Build them from trusted input. The Oracle password is an argument of the `sqlldr` process, as it is in PHP, so other users of the same machine may see it while a load runs.

## Differences from the PHP package

- `Mode::Insert` produces `TRUNCATE` and empties the table, **as it does in PHP**.
- `logs_to` passes its path to `sqlldr`. PHP reads that path but never tells `sqlldr` to write it.
- With a wildcard, headers come from the first file that matches. PHP reads the first file in the directory and its subdirectories, even if it does not match.
- `sqlldr` starts without a shell. Passwords with characters such as `@` or `/` work, and errors and `debug` hide the password. A missing executable is an error rather than exit code 127.
- The connect string uses the connection's TNS alias or service name when it has one. PHP always uses `database`.

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The example's `live_` tests run `sqlldr` when you set `ORACLE_TEST_USERNAME`, `ORACLE_TEST_PASSWORD`, `ORACLE_TEST_ALT_USERNAME`, `ORACLE_TEST_ALT_PASSWORD`, `DB_HOST`, `DB_PORT`, `DB_SERVICE_NAME`, `SQL_LOADER_PATH` and `OCI_LIB_DIR`. Both users need `CREATE SESSION`, `CREATE TABLE` and a tablespace quota. [tests/fixtures/reference.php](tests/fixtures/reference.php) records the PHP results.

Pull requests and pushes to `main` run CI. Publish the first version manually with `cargo publish`, then configure [Trusted Publishing](https://crates.io/docs/trusted-publishing) for workflow `publish.yml` and environment `crates-io`. Later, run **Actions → Publish crate** on `main`. It chooses a version from Conventional Commits, publishes it and creates the GitHub Release. If a published version has no GitHub Release, run the workflow with `sync_only`.

## License

[MIT](LICENSE.md)
