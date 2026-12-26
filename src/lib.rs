//! Load files into Oracle with SQL*Loader from Laravel for Rust.
//!
//! Register [`SqlLoaderServiceProvider`] beside Oracle's provider, then inject
//! [`SqlLoader`].
//!
//! ```no_run
//! use laravel::container::Inject;
//! use laravel_sql_loader::{Mode, SqlLoader};
//!
//! async fn import(loader: Inject<SqlLoader>) -> laravel::Result<String> {
//!     let mut load = loader
//!         .make()
//!         .in_file("/data/employees.csv")
//!         .with_headers()
//!         .mode(Mode::Truncate)
//!         .into_table("employees", []);
//!     load.execute().await?;
//!     Ok(load.logs())
//! }
//! ```

mod control;
mod csv;
mod error;
mod loader;
#[cfg(test)]
mod tests;

pub use control::{InputFile, Mode, Table};
pub use csv::{CsvFile, CsvFormat, Field, csv_headers};
pub use error::{Error, RunFailed};
pub use loader::Loader;

use laravel::{
    config::{Config, Env},
    container::Registrar,
    foundation::ServiceProvider,
};
use laravel_oracle::{Oracle, OracleConfig};
use std::{collections::BTreeMap, sync::Arc};

/// Application-level defaults. Change them in Laravel's `with_config`.
#[derive(Debug, Clone)]
pub struct SqlLoaderConfig {
    /// The connection to load into, from `SQL_LOADER_CONNECTION`. This name
    /// selects the application's Oracle settings unless `connections` has it.
    pub connection: String,
    /// The `sqlldr` executable, from `SQL_LOADER_PATH`.
    pub sqlldr: String,
    /// The local disk for control files and logs, from `SQL_LOADER_DISK`.
    pub disk: String,
    /// Describes the data files, from `SQL_LOADER_CHARACTERSET`. `None` omits
    /// the clause. Laravel treats an empty variable as unset.
    pub characterset: Option<String>,
    /// More Oracle connections, by name.
    pub connections: BTreeMap<String, OracleConfig>,
}

impl Default for SqlLoaderConfig {
    fn default() -> Self {
        Self {
            connection: "oracle".into(),
            sqlldr: "/usr/local/bin/sqlldr".into(),
            disk: "local".into(),
            characterset: Some("AL32UTF8".into()),
            connections: BTreeMap::new(),
        }
    }
}

/// Installs the settings and the [`SqlLoader`] service.
pub struct SqlLoaderServiceProvider;

impl ServiceProvider for SqlLoaderServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        let mut settings = SqlLoaderConfig::default();
        for (key, value) in [
            ("SQL_LOADER_CONNECTION", &mut settings.connection),
            ("SQL_LOADER_PATH", &mut settings.sqlldr),
            ("SQL_LOADER_DISK", &mut settings.disk),
        ] {
            if let Some(set) = env.get(key) {
                *value = set;
            }
        }
        if let Some(set) = env.get("SQL_LOADER_CHARACTERSET") {
            settings.characterset = Some(set);
        }
        config.set(settings);
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(async |app| {
            let settings = app.config().section::<SqlLoaderConfig>().clone();
            let oracle = app.resolve::<Oracle>().await?;
            Ok(SqlLoader(Arc::new(Settings {
                settings,
                oracle: oracle.config().clone(),
            })))
        });
    }
}

struct Settings {
    settings: SqlLoaderConfig,
    oracle: OracleConfig,
}

impl Settings {
    fn connection(&self, name: &str) -> Result<&OracleConfig, Error> {
        match self.settings.connections.get(name) {
            Some(config) => Ok(config),
            None if name == self.settings.connection => Ok(&self.oracle),
            None => Err(Error::Connection(name.into())),
        }
    }
}

/// Starts loads. Inject it into handlers, jobs and commands.
#[derive(Clone)]
pub struct SqlLoader(Arc<Settings>);

impl SqlLoader {
    pub fn make(&self) -> Loader {
        Loader::new(self.0.clone())
    }
}
