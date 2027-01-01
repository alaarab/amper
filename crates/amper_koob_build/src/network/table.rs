//! The type part of Koob's built description. The public Script::cases gives only
//! names. Read the payload types from the same table as Script::built, even when
//! building for a target whose code we cannot run.
use std::{fs, path::Path};

pub(super) struct Table {
    pub single: bool,
    folder: String,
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

/// The structs of Koob's own library, which are the first in every table. It has no enums.
/// If it gets more, `koob_has_no_other_types_of_its_own` in amper_koob's network tests fails.
pub(super) const LIBRARY: [&str; 2] = ["Input", "Finger"];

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
        starts_with_library(&records)?;
        let structs = records.len();
        reader.records(true, &mut records)?;
        let lists = (0..reader.int()?)
            .map(|_| reader.int())
            .collect::<Result<_, _>>()?;
        Ok(Self {
            single,
            folder: folder.into(),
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

    /// A type that the rules declare. Koob's own could stand for one that is missing otherwise.
    pub fn declared(&self, name: &str) -> Result<&Record, String> {
        let own = &self.records[LIBRARY.len()..];
        own.iter().find(|r| r.name == name).ok_or_else(|| {
            let library = if LIBRARY.contains(&name) {
                format!(
                    ". Koob's own {name} can't be sent by itself: declare a type under another name"
                )
            } else {
                ", check the names for `network` in the build script. One with type parameters \
                 can't be sent"
                    .into()
            };
            format!("the rules declare no type {name}{library}")
        })
    }

    /// Why a name doesn't say which type is meant, if there are more of them.
    pub fn ambiguous(&self, name: &str) -> Option<String> {
        let all = self.records.iter().filter(|r| r.name == name).count();
        (all > 1).then(|| {
            if LIBRARY.contains(&name) {
                format!("Koob has a type {name} of its own, so give yours another name")
            } else {
                format!("{all} files declare a type {name}, so give each its own name")
            }
        })
    }

    /// Where an error is: the file if there is only one, and otherwise the folder. Koob doesn't
    /// say which file or line a type is from, and a search in the text finds comments too.
    pub fn place(&self) -> &str {
        match &self.files[..] {
            [(file, _)] => file,
            _ => &self.folder,
        }
    }
}

pub(super) fn starts_with_library(records: &[Record]) -> Result<(), String> {
    let first = records.iter().map(|r| r.name.as_str()).take(LIBRARY.len());
    let first: Vec<_> = first.collect();
    if first == LIBRARY {
        return Ok(());
    }
    Err(format!(
        "Koob's own types start with {}, and amper_koob_build expects {}: change LIBRARY in \
         its network/table.rs",
        first.join(", "),
        LIBRARY.join(", ")
    ))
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

/// The name, whether it is an enum, and the fields or cases with their types.
#[cfg(test)]
type Shape<'a> = (&'a str, bool, &'a [(&'a str, &'a [usize])]);

#[cfg(test)]
impl Table {
    /// What a file `rules/order.koob` with these types gives.
    pub fn of(text: &str, records: &[Shape]) -> Self {
        const FIELDS: &[(&str, &[usize])] = &[("x", &[1])];
        let library = LIBRARY.map(|name| (name, false, FIELDS));
        let mut all: Vec<_> = library
            .iter()
            .chain(records)
            .map(|&(name, cases, fields)| Record {
                name: name.into(),
                cases,
                fields: fields.iter().map(|f| (f.0.into(), f.1.into())).collect(),
            })
            .collect();
        // Koob writes all enums after all structs.
        all.sort_by_key(|record| record.cases);
        Self {
            single: false,
            folder: "rules".into(),
            files: vec![("rules/order.koob".into(), text.into())],
            structs: all.iter().filter(|record| !record.cases).count(),
            records: all,
            // One list, of the first struct here.
            lists: vec![LIBRARY.len() * 16 + 9],
        }
    }
}
