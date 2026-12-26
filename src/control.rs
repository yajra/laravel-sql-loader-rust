use crate::{Field, csv::write_record};
use laravel_oracle::schema::ColumnInfo;
use std::fmt::{self, Display, Write as _};

/// The table loading method.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Requires an empty table. SQL*Loader fails if it has rows.
    Insert,
    /// Adds rows to the table.
    #[default]
    Append,
    /// Deletes the table's rows first.
    Replace,
    /// Truncates the table first.
    Truncate,
}

impl Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Insert => "INSERT",
            Self::Append => "APPEND",
            Self::Replace => "REPLACE",
            Self::Truncate => "TRUNCATE",
        })
    }
}

/// One `INFILE` clause. Values are written to the control file as given, so
/// build them from trusted input.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InputFile {
    pub path: String,
    pub bad_file: Option<String>,
    pub discard_file: Option<String>,
    pub discard_max: Option<u64>,
    /// The operating system file processing clause.
    pub os_file_proc_clause: Option<String>,
}

impl InputFile {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }
}

impl Display for InputFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.path.as_str() {
            "*" => f.write_str("INFILE *")?,
            path => write!(f, "INFILE '{path}'")?,
        }
        if let Some(clause) = &self.os_file_proc_clause {
            write!(f, " \"{clause}\"")?;
        }
        if let Some(path) = &self.bad_file {
            write!(f, " BADFILE '{path}'")?;
        }
        if let Some(path) = &self.discard_file {
            write!(f, " DISCARDFILE '{path}'")?;
        }
        if let Some(max) = self.discard_max {
            write!(f, " DISCARDMAX {max}")?;
        }
        Ok(())
    }
}

/// One `INTO TABLE` clause. Its clauses are written to the control file as
/// given, so build them from trusted input.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Table {
    /// The table to load. `Loader` quotes it for the connection.
    pub name: String,
    pub columns: Vec<String>,
    pub terminated_by: Option<String>,
    pub enclosed_by: Option<String>,
    /// Treat missing trailing columns as null.
    pub trailing: bool,
    /// Datetime formats at the table level.
    pub format_options: Vec<String>,
    /// A condition applied to each record.
    pub when: Option<String>,
    /// Select the CSV field format.
    pub csv: bool,
    /// Forbid line breaks inside fields of the CSV format.
    pub without_embedded: bool,
}

impl Display for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "INTO TABLE {}", self.name)?;
        if let Some(when) = &self.when {
            writeln!(f, "WHEN {when}")?;
        }
        let mut fields = String::new();
        if self.csv {
            fields += if self.without_embedded {
                " CSV WITHOUT EMBEDDED"
            } else {
                " CSV WITH EMBEDDED"
            };
        }
        if let Some(text) = &self.terminated_by {
            write!(fields, " TERMINATED BY '{text}'")?;
        }
        if let Some(text) = &self.enclosed_by {
            write!(fields, " OPTIONALLY ENCLOSED BY '{text}'")?;
        }
        if !fields.is_empty() {
            writeln!(f, "FIELDS{fields}")?;
        }
        for option in &self.format_options {
            writeln!(f, "{option}")?;
        }
        if self.trailing {
            writeln!(f, "TRAILING NULLCOLS")?;
        }
        writeln!(f, "(")?;
        if !self.columns.is_empty() {
            writeln!(f, "  {}", self.columns.join(",\n  "))?;
        }
        writeln!(f, ")")
    }
}

pub(crate) fn control_file(
    options: &[String],
    characterset: Option<&str>,
    files: &[InputFile],
    mode: Mode,
    tables: &[Table],
    data: &[Vec<Field>],
) -> String {
    let characterset = characterset
        .filter(|name| !name.is_empty())
        .map(|name| format!("CHARACTERSET {name}"))
        .unwrap_or_default();
    let mut text = format!(
        "OPTIONS({})\nLOAD DATA\n{characterset}\n{}\n{mode}\n{}\n",
        options.join(", "),
        lines(files),
        lines(tables),
    );
    if !data.is_empty() {
        text += "BEGINDATA\n";
        for row in data {
            write_record(&mut text, row, &Default::default());
        }
        text.pop();
    }
    text
}

fn lines(items: &[impl Display]) -> String {
    items
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Turn file headers into a field list. Unknown headers become `FILLER`.
pub(crate) fn header_columns(headers: &[String], columns: &[ColumnInfo]) -> Vec<String> {
    headers
        .iter()
        .map(|header| {
            // PHP changes only ASCII letters.
            let name = header.to_ascii_lowercase();
            let field = format!("\"{}\"", name.to_ascii_uppercase());
            let Some(column) = columns.iter().find(|column| column.name == name) else {
                return field + " FILLER";
            };
            if is_date(&column.type_name) {
                return field + " DATE";
            }
            if !column.nullable && column.type_name == "char" && column.length == 1 {
                let default = column
                    .default
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or("'0'");
                return format!("{field} \"DECODE(:{name}, '', {default}, :{name})\"");
            }
            field
        })
        .collect()
}

fn is_date(kind: &str) -> bool {
    matches!(kind, "date" | "datetime" | "timestamp")
        || kind
            .strip_prefix("timestamp(")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|digits| digits.len() == 1 && digits.as_bytes()[0].is_ascii_digit())
}
