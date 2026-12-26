//! Loads a CSV file into Oracle from an HTTP request.

use laravel::{
    Application, container::Inject, foundation::ApplicationBuilder, http::Json, now, storage,
};
use laravel_oracle::{Oracle, OracleServiceProvider};
use laravel_sql_loader::{CsvFile, Mode, SqlLoader, SqlLoaderServiceProvider, row};
use std::process::ExitCode;

#[cfg(test)]
mod tests;

const TABLE: &str = "sql_loader_employees";

async fn import(oracle: Inject<Oracle>, loader: Inject<SqlLoader>) -> laravel::Result<Json<u64>> {
    oracle
        .run(|db| {
            if !db.schema().has_table(TABLE)? {
                db.schema().create(TABLE, |table| {
                    table.string("name", 255);
                    table.integer("dept_id");
                    table.timestamps();
                })?;
            }
            Ok(())
        })
        .await?;

    let path = storage::disk("local")?
        .path("employees.csv")?
        .expect("the local disk has paths");
    CsvFile::create(&path)?
        .headers(["name", "dept_id", "created_at", "updated_at"])?
        .insert([
            row!["John Doe", 1, now(), now()],
            row!["Jane Doe", 2, now(), now()],
        ])?;

    let mut load = loader
        .make()
        .in_file(path.to_string_lossy())
        .date_format("YYYY-MM-DD HH24:MI:SS")
        .with_headers()
        .mode(Mode::Truncate)
        .into_table(TABLE, []);
    load.execute().await?;
    if !load.successful() {
        tracing::error!(logs = load.logs(), "SQL*Loader rejected the import");
        return Err(laravel::abort(500));
    }
    Ok(Json(oracle.run(|db| db.table(TABLE).count()).await?))
}

fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(OracleServiceProvider);
            providers.add(SqlLoaderServiceProvider);
        })
        .with_routing(|routing, _| {
            routing.api(|routes| {
                routes.post("/employees/import", import);
            });
        })
}

fn main() -> ExitCode {
    configure().run()
}
