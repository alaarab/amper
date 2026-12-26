//! The type part of Koob's built description. The public Script::cases gives only
//! names. Read the payload types from the same table as Script::built, even when
//! building for a target whose code we cannot run.
use std::{fs, path::Path};

pub(super) struct Table {
    pub single: bool,
    pub files: Vec<(String, String)>,
    pub records: Vec<Record>,
    lists: Vec<usize>,
    structs: usize,
}

pub(super) struct Record {
    pub name: String,
    pub cases: bool,
    // One type per field, zero or more per case.
    pub fields: Vec<(String, Vec<usize>)>,
}

pub(super) enum Type<'a> {
    Int,
    Float,
    Bool,
    Text,
    List(usize),
    Named(&'a Record),
}

const FORMAT_ERROR: &str = "unknown Koob build format (expected version 3)";

impl Table {
    pub fn read(folder: &str, out: &Path) -> Result<Self, String> {
        let load = |name: String| {
            let path = out.join(name);
            fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
        };
        // What `built!` includes says what Koob called the C, which differs between its versions.
        let built = load(format!("{folder}.built.rs"))?;
        let id = library(&built).ok_or(FORMAT_ERROR)?;
        let c = load(format!("{id}.c"))?;
        if !c.contains(&format!("const Built {id} = {{3, about,")) {
            return Err(FORMAT_ERROR.into());
        }
        let bytes = c
            .rsplit_once("static const uint8_t about[] = {")
            .and_then(|(_, tail)| tail.split_once("};"))
            .ok_or(FORMAT_ERROR)?
            .0
            .split(',')
            .map(|n| n.parse::<u8>().map_err(|_| FORMAT_ERROR))
            .collect::<Result<Vec<_>, _>>()?;
        let mut reader = Reader(&bytes);
        let single = reader.int()? != 0;
        let above = Path::new(folder).parent().unwrap_or(Path::new(""));
        let mut files = Vec::new();
        for _ in 0..reader.int()? {
            let name = reader.text()?;
            // The two built-in page sources have no file on disk.
            if name == "page" || name.ends_with("/page") {
                continue;
            }
            let text = fs::read_to_string(above.join(&name)).map_err(|e| format!("{name}: {e}"))?;
            files.push((name, text));
        }
        for _ in 0..reader.int()? {
            reader.int()?;
            reader.int()?;
        }
        let mut records = Vec::new();
        reader.records(false, &mut records)?;
        let structs = records.len();
        reader.records(true, &mut records)?;
        let lists = (0..reader.int()?)
            .map(|_| reader.int())
            .collect::<Result<_, _>>()?;
        Ok(Self {
            single,
            files,
            records,
            lists,
            structs,
        })
    }

    pub fn ty(&self, code: usize) -> Result<Type<'_>, &'static str> {
        let i = code / 16;
        Ok(match code % 16 {
            0 => Type::Int,
            1 => Type::Float,
            2 => Type::Bool,
            3 => Type::Text,
            7 => Type::List(*self.lists.get(i).ok_or(FORMAT_ERROR)?),
            8 => return Err("maps have no network encoding"),
            9 => Type::Named(self.records.get(i).ok_or(FORMAT_ERROR)?),
            10 => Type::Named(self.records.get(self.structs + i).ok_or(FORMAT_ERROR)?),
            _ => return Err("unsupported network field type"),
        })
    }

    // Source is only for diagnostics and the rules fingerprint. Never infer a type from it.
    pub fn location(&self, name: &str) -> String {
        for (file, text) in &self.files {
            let mut declaration = false;
            for (index, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or_default();
                for word in code
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .filter(|s| !s.is_empty())
                {
                    if declaration && word == name {
                        return format!("{file}:{}", index + 1);
                    }
                    declaration = matches!(word, "interface" | "enum" | "type");
                }
            }
        }
        self.files
            .first()
            .map_or_else(|| "rules:1".into(), |(file, _)| format!("{file}:1"))
    }
}

/// The name in `#[link(name = "...")]`.
fn library(built: &str) -> Option<&str> {
    let (_, rest) = built.split_once("#[link(name = \"")?;
    Some(rest.split_once('"')?.0)
}

// Unsigned LEB128. Both sequences and UTF-8 strings start with their length.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn int(&mut self) -> Result<usize, &'static str> {
        let mut n = 0;
        for shift in (0..usize::BITS).step_by(7) {
            let (&byte, rest) = self.0.split_first().ok_or(FORMAT_ERROR)?;
            self.0 = rest;
            n |= usize::from(byte & 127) << shift;
            if byte < 128 {
                return Ok(n);
            }
        }
        Err(FORMAT_ERROR)
    }

    fn text(&mut self) -> Result<String, &'static str> {
        let len = self.int()?;
        let (text, rest) = self.0.split_at_checked(len).ok_or(FORMAT_ERROR)?;
        self.0 = rest;
        String::from_utf8(text.into()).map_err(|_| FORMAT_ERROR)
    }

    fn records(&mut self, cases: bool, out: &mut Vec<Record>) -> Result<(), &'static str> {
        for _ in 0..self.int()? {
            let name = self.text()?;
            let mut fields = Vec::new();
            for _ in 0..self.int()? {
                let field = self.text()?;
                let count = if cases { self.int()? } else { 1 };
                let mut types = Vec::new();
                for _ in 0..count {
                    types.push(self.int()?);
                    self.int()?; // slot offset
                }
                fields.push((field, types));
            }
            for _ in 0..self.int()? {
                self.int()?; // slot kind
            }
            out.push(Record {
                name,
                cases,
                fields,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Network;

    fn table(code: usize) -> Table {
        Table {
            single: false,
            files: vec![(
                "rules/input.koob".into(),
                "// Input\n\ninterface Input { items: int }".into(),
            )],
            records: vec![Record {
                name: "Input".into(),
                cases: false,
                fields: vec![("items".into(), vec![code])],
            }],
            lists: vec![9],
            structs: 1,
        }
    }

    #[test]
    fn maps_and_recursion_report_the_declaration() {
        let rules = Network::new("rules", &["Input"]);
        for (code, cause) in [
            (8, "maps have no network encoding"),
            (7, "recursive network type Input"),
        ] {
            let error = rules.generate(&table(code)).unwrap_err();
            assert_eq!(error, format!("rules/input.koob:3: Input.items: {cause}"));
        }
    }

    #[test]
    fn a_change_to_step_alone_changes_the_join() {
        let rules = Network::new("rules", &["Input"]);
        let mut table = table(0);
        table.files[0]
            .1
            .push_str("\nfunction step(): int { return 1 }");
        let first = rules.generate(&table).unwrap();
        table.files[0].1 = table.files[0].1.replace("return 1", "return 2");
        let second = rules.generate(&table).unwrap();
        assert_ne!(
            first.split_once("const COMPATIBILITY").unwrap().1,
            second.split_once("const COMPATIBILITY").unwrap().1
        );
    }
}
