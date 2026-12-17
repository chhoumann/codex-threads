//! Reads JSONL archives, plain or zstd-compressed, one record at a time.

use std::borrow::Cow;
use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::marker::PhantomData;
use std::path::Path;

use anyhow::{Context, Result};
use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::model::SkippedLines;

/// The file name without its `.jsonl` or `.jsonl.zst` suffix, if it is an archive.
pub fn archive_stem(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    name.strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))
        .filter(|stem| !stem.is_empty())
}

pub fn is_compressed(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".jsonl.zst"))
}

/// Feeds each non-blank line to `parse`, streaming compressed archives. Lines that
/// `parse` rejects are skipped and summarized so one torn or corrupt record cannot
/// hide the rest of the archive. Read and decompression failures are errors.
pub fn read_lines(
    path: &Path,
    mut parse: impl FnMut(&[u8]) -> serde_json::Result<()>,
) -> Result<Option<SkippedLines>> {
    let context = || format!("failed to read {}", path.display());
    let file = File::open(path).with_context(context)?;
    let mut reader: Box<dyn BufRead> = if is_compressed(path) {
        Box::new(BufReader::new(
            zstd::Decoder::new(file).with_context(context)?,
        ))
    } else {
        Box::new(BufReader::new(file))
    };
    let mut skipped: Option<SkippedLines> = None;
    let mut line = Vec::new();
    let mut line_number = 0;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).with_context(context)? == 0 {
            return Ok(skipped);
        }
        line_number += 1;
        let record = line.trim_ascii_end();
        if record.is_empty() {
            continue;
        }
        if let Err(error) = parse(record) {
            match &mut skipped {
                Some(skipped) => skipped.lines += 1,
                None => {
                    skipped = Some(SkippedLines {
                        path: path.display().to_string(),
                        lines: 1,
                        first_line: line_number,
                        error: error.to_string(),
                    })
                }
            }
        }
    }
}

/// A string field that reads as absent when a record stores another JSON type there,
/// so an unexpected shape in a field we only peek at cannot reject the whole record.
#[derive(Debug, Default)]
pub struct Text<'a>(Option<Cow<'a, str>>);

impl<'a> Text<'a> {
    pub fn get(&self) -> Option<&str> {
        self.0.as_deref()
    }

    pub fn into_owned(self) -> Option<String> {
        self.0.map(Cow::into_owned)
    }

    /// Stores the value in `slot` unless an earlier record already did.
    pub fn fill(self, slot: &mut Option<String>) {
        if slot.is_none() {
            *slot = self.into_owned();
        }
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for Text<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(TextVisitor(PhantomData))
    }
}

struct TextVisitor<'a>(PhantomData<Text<'a>>);

impl<'de: 'a, 'a> Visitor<'de> for TextVisitor<'a> {
    type Value = Text<'a>;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Self::Value, E> {
        Ok(Text(Some(Cow::Borrowed(value))))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Text(Some(Cow::Owned(value.to_owned()))))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(Text(Some(Cow::Owned(value))))
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(Text(None))
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(Text(None))
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(Text(None))
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(Text(None))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Text(None))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Text(None))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Text(None))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::Path;

    use serde::Deserialize;
    use tempfile::tempdir;

    use super::{Text, archive_stem, read_lines};

    #[derive(Deserialize)]
    struct Record<'a> {
        #[serde(default, borrow)]
        name: Text<'a>,
    }

    #[test]
    fn archive_stem_strips_plain_and_compressed_suffixes() {
        assert_eq!(archive_stem(Path::new("a/b-c.jsonl")), Some("b-c"));
        assert_eq!(archive_stem(Path::new("a/b-c.jsonl.zst")), Some("b-c"));
        assert_eq!(archive_stem(Path::new("a/b-c.json")), None);
        assert_eq!(archive_stem(Path::new("a/.jsonl")), None);
    }

    #[test]
    fn text_fields_tolerate_other_json_types() {
        let names = [
            r#"{"name":"plain"}"#,
            r#"{"name":"esc\"aped"}"#,
            r#"{"name":{"nested":[1,{"x":null}]}}"#,
            r#"{"name":[1,2]}"#,
            r#"{"name":7}"#,
            r#"{"name":null}"#,
            r#"{}"#,
        ]
        .map(|line| {
            serde_json::from_str::<Record>(line)
                .unwrap()
                .name
                .into_owned()
        });
        assert_eq!(
            names,
            [
                Some("plain".to_string()),
                Some("esc\"aped".to_string()),
                None,
                None,
                None,
                None,
                None
            ]
        );
    }

    #[test]
    fn read_lines_skips_corrupt_lines_in_compressed_archives() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("t.jsonl.zst");
        let mut encoder = zstd::Encoder::new(std::fs::File::create(&path).unwrap(), 0).unwrap();
        encoder
            .write_all(b"{\"name\":\"a\"}\n\n{\"na\xffme\n{\"name\":\"b\"}\r\n{\"name\":")
            .unwrap();
        encoder.finish().unwrap();

        let mut names = Vec::new();
        let skipped = read_lines(&path, |line| {
            names.push(serde_json::from_slice::<Record>(line)?.name.into_owned());
            Ok(())
        })
        .unwrap()
        .expect("corrupt lines were not reported");
        assert_eq!(names, [Some("a".to_string()), Some("b".to_string())]);
        assert_eq!((skipped.lines, skipped.first_line), (2, 3));
    }

    #[test]
    fn read_lines_fails_on_a_truncated_compressed_stream() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("t.jsonl.zst");
        let compressed = zstd::encode_all(&b"{\"name\":\"a\"}\n".repeat(1000)[..], 0).unwrap();
        std::fs::write(&path, &compressed[..compressed.len() / 2]).unwrap();
        let error = read_lines(&path, |_| Ok(())).unwrap_err();
        assert!(format!("{error:#}").contains("t.jsonl.zst"), "{error:#}");
    }
}
