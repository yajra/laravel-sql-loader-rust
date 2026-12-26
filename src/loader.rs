use crate::{
    Error, Field, InputFile, Mode, RunFailed, Settings, Table,
    control::{control_file, header_columns},
    csv::csv_headers,
};
use laravel::{
    process::{Process, ProcessResult, ProcessTimedOut},
    storage::{self, Disk},
    str::uuid,
    time::ExactDuration,
};
use laravel_oracle::{Oracle, OracleConfig, schema::ColumnInfo};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };
const DATE_FORMAT: &str = r#"YYYY-MM-DD"T"HH24:MI:SS."000000Z""#;

/// Builds and runs one SQL*Loader command. Builder methods keep the first
/// error for [`execute`](Self::execute).
#[must_use = "a load does nothing until it executes"]
pub struct Loader {
    settings: Arc<Settings>,
    options: Vec<String>,
    files: Vec<InputFile>,
    tables: Vec<Target>,
    mode: Mode,
    control: Option<String>,
    log: Option<PathBuf>,
    data: Vec<Vec<Field>>,
    connection: Option<String>,
    headers: Vec<String>,
    constants: Vec<String>,
    characterset: Option<String>,
    disk: Option<String>,
    date_format: String,
    timeout: Option<ExactDuration>,
    delete_files: bool,
    result: Option<ProcessResult>,
    logs: Option<String>,
    error: Option<Error>,
    #[cfg(test)]
    pub(crate) columns: Option<Vec<ColumnInfo>>,
}

/// A table with the settings that applied when it was added.
struct Target {
    table: Table,
    connection: Option<String>,
    headers: Vec<String>,
    constants: Vec<String>,
    resolved: bool,
}

struct Command {
    control: String,
    name: String,
    disk: Disk,
    log: PathBuf,
    arguments: Vec<String>,
}

impl Loader {
    pub(crate) fn new(settings: Arc<Settings>) -> Self {
        Self {
            settings,
            options: vec![],
            files: vec![],
            tables: vec![],
            mode: Mode::default(),
            control: None,
            log: None,
            data: vec![],
            connection: None,
            headers: vec![],
            constants: vec![],
            characterset: None,
            disk: None,
            date_format: DATE_FORMAT.into(),
            timeout: Some(Duration::from_secs(3600).into()),
            delete_files: false,
            result: None,
            logs: None,
            error: None,
            #[cfg(test)]
            columns: None,
        }
    }

    fn fail(mut self, error: Error) -> Self {
        self.error.get_or_insert(error);
        self
    }

    /// Replace the SQL*Loader options, such as `skip=1`.
    pub fn options<T: Into<String>>(mut self, options: impl IntoIterator<Item = T>) -> Self {
        self.options = options.into_iter().map(Into::into).collect();
        self
    }

    pub fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// Name the Oracle connection. Call it before `into_table`.
    pub fn connection(mut self, name: impl Into<String>) -> Self {
        self.connection = Some(name.into());
        self
    }

    /// Name the local disk for the control file and log.
    pub fn disk(mut self, name: impl Into<String>) -> Self {
        self.disk = Some(name.into());
        self
    }

    /// Name the control file on the disk. The default is a random name. Loads
    /// that share a name must not run at the same time.
    pub fn control_file_name(mut self, name: impl Into<String>) -> Self {
        let mut name = name.into();
        if !name.ends_with(".ctl") {
            name += ".ctl";
        }
        self.control = Some(name);
        self
    }

    /// Write the SQL*Loader log to a filesystem path. The directory must
    /// exist. SQL*Loader adds `.log` to a file name without an extension.
    pub fn logs_to(mut self, path: impl Into<PathBuf>) -> Self {
        let mut path = path.into();
        let named = path
            .file_name()
            .is_some_and(|name| !name.as_encoded_bytes().contains(&b'.'));
        if named && path != Path::new(NULL_DEVICE) {
            path.as_mut_os_string().push(".log");
        }
        self.log = (!path.as_os_str().is_empty()).then_some(path);
        self
    }

    /// Describe the data files. An empty value omits the clause.
    pub fn characterset(mut self, name: impl Into<String>) -> Self {
        self.characterset = Some(name.into());
        self
    }

    /// Set the format of dates in the data. Call it before `into_table`.
    pub fn date_format(mut self, format: impl Into<String>) -> Self {
        self.date_format = format.into();
        self
    }

    /// Add fields such as `file_id CONSTANT 1` to the tables that follow.
    pub fn constants<T: Into<String>>(mut self, fields: impl IntoIterator<Item = T>) -> Self {
        self.constants = fields.into_iter().map(Into::into).collect();
        self
    }

    /// Limit the run. The default is an hour.
    pub fn timeout(mut self, limit: impl Into<ExactDuration>) -> Self {
        self.timeout = Some(limit.into());
        self
    }

    /// Remove the time limit.
    pub fn forever(mut self) -> Self {
        self.timeout = None;
        self
    }

    /// Delete the control file and log after SQL*Loader exits. If the load was
    /// successful, also delete the input files, bad files and discard files,
    /// except input files matched by a wildcard. Everything is kept when
    /// SQL*Loader cannot start or times out. Read the log with
    /// [`logs`](Self::logs).
    pub fn delete_files_after_run(mut self) -> Self {
        self.delete_files = true;
        self
    }

    /// Add a data file. The path may use the wildcards `*` and `?`.
    pub fn in_file(self, path: impl Into<String>) -> Self {
        self.in_file_with(InputFile::new(path))
    }

    /// Add a data file with its bad file, discard file and other clauses.
    pub fn in_file_with(mut self, file: InputFile) -> Self {
        if !wildcard(&file.path)
            && let Err(error) = fs::metadata(&file.path)
        {
            return self.fail(Error::File(file.path.into(), error.kind()));
        }
        self.files.push(file);
        self
    }

    /// Load rows from the control file instead of data files. Build mixed rows
    /// with [`row!`](crate::row).
    pub fn begin_data<R, T>(mut self, rows: impl IntoIterator<Item = R>) -> Self
    where
        R: IntoIterator<Item = T>,
        T: Into<Field>,
    {
        self.files = vec![InputFile::new("*")];
        self.data = rows
            .into_iter()
            .map(|row| row.into_iter().map(Into::into).collect())
            .collect();
        self
    }

    /// Read the field list for the tables that follow from the first record of
    /// the first file and replace the options with `skip=1`. With a wildcard,
    /// the first matching file by name supplies the headers.
    pub fn with_headers(self) -> Self {
        let mut loader = self.options(["skip=1"]);
        if loader.error.is_some() {
            return loader;
        }
        let path = match loader.files.first() {
            Some(file) if file.path != "*" => file.path.clone(),
            _ => return loader.fail(Error::HeadersNeedFile),
        };
        let path = if wildcard(&path) {
            match first_match(&path) {
                Ok(Some(found)) => found,
                Ok(None) => return loader.fail(Error::NoMatch(path)),
                Err(error) => return loader.fail(Error::File(path.into(), error.kind())),
            }
        } else {
            path.into()
        };
        match csv_headers(&path) {
            Ok(headers) => loader.headers = headers,
            Err(error) => return loader.fail(Error::File(path, error.kind())),
        }
        loader
    }

    /// Add a table. Without columns, the fields come from `with_headers`.
    pub fn into_table<'a>(
        self,
        name: impl Into<String>,
        columns: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        self.into_table_with(name, columns, |_| {})
    }

    /// Add a table and change its defaults, which are comma-separated fields
    /// optionally enclosed by double quotes with trailing null columns.
    pub fn into_table_with<'a>(
        mut self,
        name: impl Into<String>,
        columns: impl IntoIterator<Item = &'a str>,
        configure: impl FnOnce(&mut Table),
    ) -> Self {
        let mut table = Table {
            name: name.into(),
            columns: columns.into_iter().map(Into::into).collect(),
            terminated_by: Some(",".into()),
            enclosed_by: Some("\"".into()),
            trailing: true,
            ..Table::default()
        };
        configure(&mut table);
        if table.format_options.is_empty() {
            table.format_options = [
                "DATE FORMAT",
                "TIMESTAMP FORMAT",
                "TIMESTAMP WITH TIME ZONE",
                "TIMESTAMP WITH LOCAL TIME ZONE",
            ]
            .map(|kind| format!("{kind} '{}'", self.date_format))
            .into();
        }
        self.tables.push(Target {
            headers: if table.columns.is_empty() {
                self.headers.clone()
            } else {
                vec![]
            },
            table,
            connection: self.connection.clone(),
            constants: self.constants.clone(),
            resolved: false,
        });
        self
    }

    fn oracle(&self, name: Option<&str>) -> Result<OracleConfig, Error> {
        let name = name.unwrap_or(&self.settings.settings.connection);
        self.settings.connection(name).cloned()
    }

    async fn table_columns(
        &self,
        config: OracleConfig,
        table: &str,
    ) -> laravel::Result<Vec<ColumnInfo>> {
        #[cfg(test)]
        if let Some(columns) = &self.columns {
            return Ok(columns.clone());
        }
        let name = table.to_owned();
        Oracle::new(config)
            .run(move |db| db.schema().columns(&name))
            .await
            .map_err(|error| error.context(format!("columns of [{table}]")))
    }

    /// Return the control file without running SQL*Loader. It queries the
    /// table's columns when the fields come from `with_headers`.
    pub async fn control_file(&mut self) -> laravel::Result<String> {
        if let Some(error) = &self.error {
            return Err(error.clone().into());
        }
        for i in 0..self.tables.len() {
            let target = &self.tables[i];
            if target.resolved {
                continue;
            }
            let config = self.oracle(target.connection.as_deref())?;
            let name = table_name(&config, &target.table.name)?;
            let mut fields = if target.headers.is_empty() {
                target.table.columns.clone()
            } else {
                let columns = self.table_columns(config, &target.table.name).await?;
                header_columns(&target.headers, &columns)
            };
            let target = &mut self.tables[i];
            fields.append(&mut target.constants);
            target.table.name = name;
            target.table.columns = fields;
            target.resolved = true;
        }
        let tables: Vec<Table> = self.tables.iter().map(|t| t.table.clone()).collect();
        let characterset =
            self.characterset
                .as_deref()
                .or(self.settings.settings.characterset.as_deref());
        Ok(control_file(
            &self.options,
            characterset,
            &self.files,
            self.mode,
            &tables,
            &self.data,
        ))
    }

    async fn prepare(&mut self) -> laravel::Result<Command> {
        if self.error.is_none() && self.tables.is_empty() {
            return Err(Error::NoTable.into());
        }
        if self.error.is_none() && self.files.is_empty() {
            return Err(Error::NoInput.into());
        }
        let control = self.control_file().await?;
        let config = self.oracle(self.connection.as_deref())?;
        let name = self
            .control
            .get_or_insert_with(|| format!("{}.ctl", uuid()))
            .clone();
        let disk_name = self.disk.as_deref().unwrap_or(&self.settings.settings.disk);
        let disk = storage::disk(disk_name)?;
        let path = disk
            .path(&name)?
            .ok_or_else(|| Error::RemoteDisk(disk_name.into()))?;
        let log = self
            .log
            .get_or_insert_with(|| path.with_extension("log"))
            .clone();
        let arguments = vec![
            format!("userid={}", user_id(&config)),
            format!("control={}", quote_path(&path.to_string_lossy())),
            format!("log={}", quote_path(&log.to_string_lossy())),
        ];
        Ok(Command {
            control,
            name,
            disk,
            log,
            arguments,
        })
    }

    fn redact(&self, text: &str) -> String {
        match self.oracle(self.connection.as_deref()) {
            Ok(config) => redact(text, &config),
            Err(_) => text.into(),
        }
    }

    /// Write the control file and run SQL*Loader. Like other processes, a
    /// nonzero exit is a result rather than an error. SQL*Loader exits with 2
    /// when it rejects rows, so check [`successful`](Self::successful). The
    /// result's command contains the password, so do not log it.
    pub async fn execute(&mut self) -> laravel::Result<&ProcessResult> {
        self.result = None;
        self.logs = None;
        let command = self.prepare().await?;
        command.disk.put(&command.name, command.control).await?;
        let binary = self.settings.settings.sqlldr.clone();
        // Relative data files resolve from here, as they did in in_file.
        let process = Process::new(std::iter::once(binary).chain(command.arguments))
            .path(env::current_dir()?);
        let process = match self.timeout {
            Some(limit) => process.timeout(limit),
            None => process.forever(),
        };
        let result = process.run().await.map_err(|error| RunFailed {
            message: self.redact(&error.to_string()),
            timed_out: error.is::<ProcessTimedOut>(),
            kind: error.downcast_ref::<io::Error>().map(io::Error::kind),
        })?;
        self.result = Some(result);
        if self.delete_files {
            self.logs = read_log(&command.log);
            self.delete_generated(&command.log)?;
            command.disk.delete(&command.name).await?;
        }
        self.result()
    }

    fn delete_generated(&self, log: &Path) -> io::Result<()> {
        let mut paths = vec![log];
        // Keep the data files when rows were not loaded or were rejected.
        if self.successful() {
            for file in &self.files {
                if !wildcard(&file.path) {
                    paths.push(file.path.as_ref());
                }
                paths.extend(file.bad_file.as_ref().map(Path::new));
                paths.extend(file.discard_file.as_ref().map(Path::new));
            }
        }
        let mut failed = Ok(());
        for path in paths.into_iter().filter(|path| path.is_file()) {
            match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => failed = Err(error),
                _ => {}
            }
        }
        failed
    }

    /// Describe the command, control file and any result, with the password
    /// hidden. It does not run SQL*Loader.
    pub async fn debug(&mut self) -> laravel::Result<String> {
        let command = self.prepare().await?;
        let line = format!(
            "{} {}",
            self.settings.settings.sqlldr,
            command.arguments.join(" ")
        );
        let mut text = format!(
            "Command:\n{}\n\nControl File:\n{}\n",
            self.redact(&line),
            command.control
        );
        if let Some(result) = &self.result {
            text += &format!(
                "Output:{}\n\nError Output:\n{}\nExit Code: {}\n\n",
                result.output(),
                result.error_output(),
                result
                    .exit_code()
                    .map(|code| code.to_string())
                    .unwrap_or_default()
            );
        }
        Ok(text)
    }

    /// The finished process. Its command contains the password.
    pub fn result(&self) -> laravel::Result<&ProcessResult> {
        self.result
            .as_ref()
            .ok_or_else(|| Error::NotExecuted.into())
    }

    /// Whether SQL*Loader ran and loaded every row.
    pub fn successful(&self) -> bool {
        self.result.as_ref().is_some_and(ProcessResult::successful)
    }

    /// SQL*Loader's standard output.
    pub fn output(&self) -> String {
        self.result
            .as_ref()
            .map_or("No output available".into(), |r| r.output().into_owned())
    }

    /// SQL*Loader's standard error.
    pub fn error_output(&self) -> String {
        self.result
            .as_ref()
            .map_or("No error output available".into(), |r| {
                r.error_output().into_owned()
            })
    }

    /// The SQL*Loader log.
    pub fn logs(&self) -> String {
        self.logs
            .clone()
            .or_else(|| self.log.as_deref().and_then(read_log))
            .unwrap_or_else(|| "No log file available".into())
    }
}

fn read_log(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn wildcard(path: &str) -> bool {
    path.contains(['*', '?'])
}

/// The first file by name that a wildcard in the last path segment matches.
fn first_match(pattern: &str) -> io::Result<Option<PathBuf>> {
    let path = Path::new(pattern);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let mut first: Option<PathBuf> = None;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if matches(name.as_bytes(), entry.file_name().as_encoded_bytes())
            && path.is_file()
            && first.as_ref().is_none_or(|current| path < *current)
        {
            first = Some(path);
        }
    }
    Ok(first)
}

fn matches(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern, name) {
        ([], []) => true,
        ([b'*', rest @ ..], _) => {
            matches(rest, name) || (!name.is_empty() && matches(pattern, &name[1..]))
        }
        ([b'?', rest @ ..], [_, tail @ ..]) => matches(rest, tail),
        ([a, rest @ ..], [b, tail @ ..]) => a == b && matches(rest, tail),
        _ => false,
    }
}

/// Apply the connection's prefixes and Oracle quoting.
fn table_name(config: &OracleConfig, name: &str) -> laravel::Result<String> {
    let sql = config.table(name).to_sql()?.sql;
    match sql.strip_prefix("select * from ") {
        Some(table) => Ok(table.into()),
        None => Err(Error::Table(name.into()).into()),
    }
}

fn connect_string(config: &OracleConfig) -> String {
    if !config.tns.is_empty() {
        return config.tns.clone();
    }
    let database = if config.service_name.is_empty() {
        &config.database
    } else {
        &config.service_name
    };
    format!("{}:{}/{database}", config.host, config.port)
}

/// SQL*Loader splits this value on slashes and at signs, so a password that is
/// not a plain identifier is quoted.
pub(crate) fn user_id(config: &OracleConfig) -> String {
    format!(
        "{}/{}@{}",
        config.username,
        quote_password(&config.password),
        connect_string(config)
    )
}

fn quote_password(password: &str) -> String {
    let simple = password
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_$#".contains(c))
        && !password.starts_with(|c: char| !c.is_ascii_alphabetic());
    let quoted = password.len() > 1 && password.starts_with('"') && password.ends_with('"');
    if simple || quoted {
        return password.into();
    }
    // SQL*Loader reads backslashes as escapes only before a quote, including
    // the closing one.
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in password.chars().chain(['"']) {
        if matches!(c, '"' | '\'') {
            out.extend(std::iter::repeat_n('\\', backslashes));
        }
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
        out.push(c);
    }
    out
}

/// Quote a path that SQL*Loader would split into several values. A quote
/// inside the same quotes is doubled.
fn quote_path(path: &str) -> String {
    // Backslashes are escapes, but on Windows they separate directories.
    let path = if cfg!(windows) {
        path.to_owned()
    } else {
        path.replace('\\', "\\\\")
    };
    let special = |c: char| c.is_ascii_whitespace() || "\u{b},=()'\"".contains(c);
    if !path.contains(special) {
        path
    } else if path.contains('\'') {
        format!("\"{}\"", path.replace('"', "\"\""))
    } else {
        format!("'{path}'")
    }
}

/// Hide the password in a command, however its shell quoting was written.
fn redact(text: &str, config: &OracleConfig) -> String {
    let before = format!("userid={}/", config.username);
    let after = format!("@{}", connect_string(config));
    let mut parts = text.split(&before);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out += &before;
        out += "***";
        if let Some(at) = part.find(&after) {
            out += &part[at..];
        }
    }
    out
}
