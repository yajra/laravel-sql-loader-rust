use laravel::time::{Timestamp, ZonedDateTime, civil};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

/// One CSV value. `None` and `false` are empty and `true` is `1`, as in PHP.
/// Date times use `YYYY-MM-DD HH24:MI:SS`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Field(pub(crate) String);

impl From<bool> for Field {
    fn from(value: bool) -> Self {
        Self(if value { "1".into() } else { String::new() })
    }
}
impl<T: Into<Field>> From<Option<T>> for Field {
    fn from(value: Option<T>) -> Self {
        value.map(Into::into).unwrap_or_default()
    }
}
macro_rules! display {
    ($($kind:ty),*) => {$(
        impl From<$kind> for Field {
            fn from(value: $kind) -> Self {
                Self(value.to_string())
            }
        }
    )*};
}
display!(
    &str, &String, char, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64
);
impl From<String> for Field {
    fn from(value: String) -> Self {
        Self(value)
    }
}
macro_rules! time {
    ($($kind:ty => $format:literal),*) => {$(
        impl From<$kind> for Field {
            fn from(value: $kind) -> Self {
                Self::from(&value)
            }
        }
        impl From<&$kind> for Field {
            fn from(value: &$kind) -> Self {
                Self(value.strftime($format).to_string())
            }
        }
    )*};
}
time!(
    ZonedDateTime => "%Y-%m-%d %H:%M:%S",
    Timestamp => "%Y-%m-%d %H:%M:%S",
    civil::DateTime => "%Y-%m-%d %H:%M:%S",
    civil::Date => "%Y-%m-%d"
);

/// Build one row of mixed values for [`CsvFile::insert`] or
/// [`Loader::begin_data`](crate::Loader::begin_data).
///
/// ```
/// let row = laravel_sql_loader::row!["John", 1, None::<String>];
/// assert_eq!(row.len(), 3);
/// ```
#[macro_export]
macro_rules! row {
    ($($value:expr),* $(,)?) => {
        ::std::vec![$($crate::Field::from($value)),*]
    };
}

/// Punctuation for [`CsvFile::append_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvFormat {
    pub separator: char,
    pub enclosure: char,
    pub escape: char,
    pub eol: String,
}

impl Default for CsvFormat {
    fn default() -> Self {
        Self {
            separator: ',',
            enclosure: '"',
            escape: '\\',
            eol: "\n".into(),
        }
    }
}

/// Writes the CSV dialect SQL*Loader control files expect. File access is
/// synchronous, so write large files inside `laravel::task::spawn_blocking`.
#[derive(Debug)]
pub struct CsvFile {
    path: PathBuf,
    file: File,
}

impl CsvFile {
    /// Create or empty a file, along with its directory.
    pub fn create(path: impl Into<PathBuf>) -> io::Result<Self> {
        Self::open(path.into(), OpenOptions::new().write(true).truncate(true))
    }

    /// Open a file for adding rows, creating it when missing.
    pub fn append_to(path: impl Into<PathBuf>) -> io::Result<Self> {
        Self::open(path.into(), OpenOptions::new().append(true))
    }

    fn open(path: PathBuf, options: &mut OpenOptions) -> io::Result<Self> {
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        let file = options.create(true).open(&path)?;
        Ok(Self { path, file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_empty(&self) -> io::Result<bool> {
        Ok(self.file.metadata()?.len() == 0)
    }

    /// Write the header row unless the file already has contents.
    pub fn headers<T: Into<Field>>(
        &mut self,
        names: impl IntoIterator<Item = T>,
    ) -> io::Result<&mut Self> {
        if self.is_empty()? {
            self.append(names)?;
        }
        Ok(self)
    }

    pub fn append<T: Into<Field>>(
        &mut self,
        fields: impl IntoIterator<Item = T>,
    ) -> io::Result<&mut Self> {
        self.append_with(&CsvFormat::default(), fields)
    }

    pub fn append_with<T: Into<Field>>(
        &mut self,
        format: &CsvFormat,
        fields: impl IntoIterator<Item = T>,
    ) -> io::Result<&mut Self> {
        let fields: Vec<Field> = fields.into_iter().map(Into::into).collect();
        let mut record = String::new();
        write_record(&mut record, &fields, format);
        self.file.write_all(record.as_bytes())?;
        Ok(self)
    }

    pub fn insert<R, T>(&mut self, rows: impl IntoIterator<Item = R>) -> io::Result<&mut Self>
    where
        R: IntoIterator<Item = T>,
        T: Into<Field>,
    {
        let mut writer = io::BufWriter::new(&self.file);
        let mut record = String::new();
        for row in rows {
            let fields: Vec<Field> = row.into_iter().map(Into::into).collect();
            record.clear();
            write_record(&mut record, &fields, &CsvFormat::default());
            writer.write_all(record.as_bytes())?;
        }
        writer.flush()?;
        drop(writer);
        Ok(self)
    }

    /// Read the file's contents.
    pub fn get(&self) -> io::Result<String> {
        fs::read_to_string(&self.path)
    }
}

pub(crate) fn write_record(out: &mut String, fields: &[Field], format: &CsvFormat) {
    let special = [
        format.separator,
        format.enclosure,
        format.escape,
        '\n',
        '\r',
        '\t',
        ' ',
    ];
    for (i, Field(text)) in fields.iter().enumerate() {
        if i > 0 {
            out.push(format.separator);
        }
        if !text.contains(special) {
            out.push_str(text);
            continue;
        }
        out.push(format.enclosure);
        // PHP leaves an enclosure undoubled when it follows the escape character.
        let mut escaped = false;
        for c in text.chars() {
            if c == format.escape {
                escaped = true;
            } else {
                if c == format.enclosure && !escaped {
                    out.push(c);
                }
                escaped = false;
            }
            out.push(c);
        }
        out.push(format.enclosure);
    }
    out.push_str(&format.eol);
}

/// Read the first record of a CSV file.
pub fn csv_headers(path: impl AsRef<Path>) -> io::Result<Vec<String>> {
    read_headers(BufReader::new(File::open(path)?))
}

/// Follow PHP's `fgetcsv`, then drop line breaks inside headers.
pub(crate) fn read_headers(mut reader: impl BufRead) -> io::Result<Vec<String>> {
    let mut bytes = Vec::new();
    let mut quoted = false;
    // A quoted header can continue on the next line.
    loop {
        let start = bytes.len();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        let mut escaped = false;
        for &byte in &bytes[start..] {
            if byte == b'\\' && quoted && !escaped {
                escaped = true;
                continue;
            }
            if byte == b'"' && !escaped {
                quoted = !quoted;
            }
            escaped = false;
        }
        if !quoted {
            break;
        }
    }
    if bytes.is_empty() {
        return Ok(vec![]);
    }
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_suffix('\n').unwrap_or(&text);
    let mut rest = text.strip_suffix('\r').unwrap_or(text);
    let mut headers = Vec::new();
    loop {
        let mut field = String::new();
        if let Some(inner) = rest.trim_start_matches([' ', '\t']).strip_prefix('"') {
            let mut chars = inner.char_indices().peekable();
            rest = "";
            while let Some((i, c)) = chars.next() {
                field.push(c);
                match c {
                    '\\' => field.extend(chars.next().map(|(_, next)| next)),
                    '"' if chars.next_if(|(_, next)| *next == '"').is_none() => {
                        field.pop();
                        rest = &inner[i + 1..];
                        break;
                    }
                    _ => {}
                }
            }
        }
        let next = rest.split_once(',');
        field.push_str(next.map_or(rest, |(tail, _)| tail));
        headers.push(field.replace(['\r', '\n'], ""));
        match next {
            Some((_, more)) => rest = more,
            None => return Ok(headers),
        }
    }
}
