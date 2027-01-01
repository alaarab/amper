//! Rust records for the types in a compiled folder.
mod emit;
mod table;

use std::{collections::BTreeMap, fmt::Write, path::PathBuf};
use table::{Record, Table, Type};

/// What the workspace uses of Koob: a commit, or a version once the pin is one. Another compiler
/// or runtime can give other results for the same rules, so it is a part of `COMPATIBILITY`.
const KOOB: &str = "33085ccf76387022d2f2ba3d2c1d027d7982fa4b";

/// Like [crate::code], also writing `FOLDER.network.rs` in OUT_DIR.
/// Name the records and enums the game exchanges. Their field types come with them.
pub fn network(folder: &str, names: &[&str]) {
    Network::new(folder, names).build();
}

/// Build network types with conversions to records an existing game already sends.
pub struct Network<'a> {
    folder: &'a str,
    names: &'a [&'a str],
    types: bool,
    nested: Vec<Nested<'a>>,
    bindings: Vec<Binding<'a>>,
}

struct Binding<'a> {
    name: &'a str,
    rust: &'a str,
    paths: &'a [(&'a str, &'a str)],
}

/// The Rust type of the record at a path in a bound one.
struct Nested<'a> {
    name: &'a str,
    path: &'a str,
    rust: &'a str,
}

impl<'a> Network<'a> {
    /// Select Koob types as in [network()].
    pub fn new(folder: &'a str, names: &'a [&'a str]) -> Self {
        Self {
            folder,
            names,
            types: false,
            nested: Vec::new(),
            bindings: Vec::new(),
        }
    }

    /// The folder holds rules for `Rules::open`: puts `amper.koob` there, as [`crate::rules`] does.
    #[must_use]
    pub fn rules(mut self) -> Self {
        self.types = true;
        self
    }

    /// Convert an integer record to and from an existing Rust record. Fields use
    /// snake case unless a pair gives a Koob name and its Rust path, e.g.
    /// `("moveX", "held.move_x")`, whose type [`Self::nested`] gives. Narrowing checks every
    /// integer. A field of the Rust record that no Koob field goes to is an error from rustc.
    #[must_use]
    pub fn bind(mut self, name: &'a str, rust: &'a str, paths: &'a [(&'a str, &'a str)]) -> Self {
        self.bindings.push(Binding { name, rust, paths });
        self
    }

    /// Give the Rust type of a record inside of the one that `name` is bound to, e.g.
    /// `nested("Command", "held", "crate::Held")` for paths such as `held.move_x`.
    /// A type with parameters needs an alias here.
    #[must_use]
    pub fn nested(mut self, name: &'a str, path: &'a str, rust: &'a str) -> Self {
        self.nested.push(Nested { name, path, rust });
        self
    }

    /// Compile the folder once and write the selected Rust types beside the built rules.
    pub fn build(self) {
        if self.types {
            crate::rules(self.folder);
        } else {
            crate::code(self.folder);
        }
        let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("build script"));
        let source = Table::read(self.folder, &out)
            .and_then(|table| self.generate(&table))
            .unwrap_or_else(|e| koob::build::stop(&e));
        let file = out.join(format!("{}.network.rs", self.folder));
        std::fs::write(&file, source)
            .unwrap_or_else(|e| koob::build::stop(&format!("{}: {e}", file.display())));
    }

    fn generate(&self, table: &Table) -> Result<String, String> {
        self.source(table)
            .map_err(|e| format!("{}: {e}", table.place()))
    }

    fn source(&self, table: &Table) -> Result<String, String> {
        if self.names.is_empty() {
            return Err("select at least one network type".into());
        }
        let mut generator = Generator {
            table,
            seen: BTreeMap::new(),
            source: String::new(),
            helpers: false,
        };
        for &name in self.names {
            generator.record(table.declared(name)?)?;
        }
        for binding in &self.bindings {
            let name = binding.name;
            let record = table
                .records
                .iter()
                .find(|r| r.name == name && generator.seen.contains_key(name))
                .ok_or_else(|| format!("select {name} before binding it"))?;
            binding
                .emit(record, &self.nested, &mut generator.source)
                .map_err(|e| format!("{name}: {e}"))?;
        }
        for Nested { name, path, .. } in &self.nested {
            if !self.bindings.iter().any(|b| b.name == *name) {
                return Err(format!("bind {name} to say what is at {path} in it"));
            }
        }
        let mut source = String::from("use amper_koob::network::Network as KoobNetwork;\n\n");
        if generator.helpers {
            source.push_str("pub mod values {\n");
            source.push_str(&indent(include_str!("values.rs")));
            source.push_str("}\n");
        }
        source.push_str(&generator.source);

        // Include changes to function bodies as well as changes to the codec.
        let hash = fingerprint(&[KOOB, env!("CARGO_PKG_VERSION")], &table.files);
        writeln!(
            source,
            "pub const COMPATIBILITY: u64 = amper_core::wire::schema_fold(&[\n    {hash},"
        )
        .unwrap();
        for name in generator.seen.keys() {
            writeln!(source, "    <{name} as amper_core::wire::Wire>::SCHEMA,\n    <{name} as amper_core::wire::Delta>::SCHEMA,").unwrap();
        }
        source.push_str("]);\n");
        Ok(format!(
            "#[allow(non_snake_case, non_camel_case_types, bindings_with_variant_name)]\nmod records {{\n{}}}\npub use records::*;\n",
            indent(&source)
        ))
    }
}

#[derive(Clone)]
struct Field {
    rust: String,
    copy: bool,
    flat: bool,
}

struct Generator<'a> {
    table: &'a Table,
    // None means the type is still being visited.
    seen: BTreeMap<&'a str, Option<Field>>,
    source: String,
    helpers: bool,
}

impl<'a> Generator<'a> {
    fn field(&mut self, code: usize) -> Result<Field, String> {
        let mut field = Field {
            rust: String::new(),
            copy: true,
            flat: true,
        };
        field.rust = match self.table.ty(code)? {
            Type::Int => "i64".into(),
            Type::Bool => "bool".into(),
            Type::Float if self.table.single => "f32".into(),
            Type::Float => {
                self.helpers = true;
                "values::Number".into()
            }
            Type::Text => {
                self.helpers = true;
                field.copy = false;
                "values::Text".into()
            }
            Type::List(item) => {
                self.helpers = true;
                field.copy = false;
                field.flat = false;
                format!("values::List<{}>", self.field(item)?.rust)
            }
            Type::Named(record) => return self.record(record),
        };
        Ok(field)
    }

    fn record(&mut self, record: &'a Record) -> Result<Field, String> {
        let name = record.name.as_str();
        if let Some(done) = self.seen.get(name) {
            return done
                .clone()
                .ok_or_else(|| format!("recursive network type {name}"));
        }
        if name.contains('<') {
            return Err(format!(
                "{name} has type parameters, so declare a type without them for the network"
            ));
        }
        usable(name, name, TYPES)?;
        if let Some(why) = self.table.ambiguous(name) {
            return Err(why);
        }
        if record.fields.is_empty() {
            return Err(format!(
                "{name} has nothing to send, so give it a field in the rules or leave it out"
            ));
        }
        self.seen.insert(name, None);
        let mut shape = Field {
            rust: name.into(),
            copy: true,
            flat: true,
        };
        let mut types = Vec::new();
        for (field, codes) in &record.fields {
            // A case stands behind the name of its enum, where it hides nothing.
            let taken = if record.cases { "" } else { FIELDS };
            usable(&format!("{name}.{field}"), field, taken)?;
            let mut group = Vec::new();
            for &code in codes {
                let ty = self
                    .field(code)
                    .map_err(|e| format!("{name}.{field}: {e}"))?;
                shape.copy &= ty.copy;
                shape.flat &= !record.cases && ty.flat;
                group.push(ty.rust);
            }
            types.push(group);
        }
        if record.cases && record.fields.len() > 256 {
            return Err(format!(
                "{name} has more than 256 cases, which a byte can't count"
            ));
        }
        record.emit(&shape, &types, &mut self.source);
        self.seen.insert(name, Some(shape.clone()));
        Ok(shape)
    }
}

/// The same on every system: Git can write the line ends of a checkout as CRLF, and Koob already
/// gives the paths with `/`.
fn fingerprint(versions: &[&str], files: &[(String, String)]) -> u64 {
    let mut hash = 14_695_981_039_346_656_037u64;
    let mut add = |part: &str| {
        for b in part.bytes().chain([0]) {
            hash = (hash ^ u64::from(b)).wrapping_mul(1_099_511_628_211);
        }
    };
    versions.iter().for_each(|version| add(version));
    for (path, text) in files {
        add(path);
        add(&text.replace("\r\n", "\n"));
    }
    hash
}

fn indent(source: &str) -> String {
    let mut out = String::new();
    for line in source.lines() {
        if !line.is_empty() {
            out.push_str("    ");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Words that Rust reads as something else.
const RESERVED: &str = "as break const continue crate else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while async await dyn abstract become box do final macro override priv typeof unsized virtual yield try gen _";
/// Types that would hide those the generated code uses, or that `amper_derive` knows by name.
const TYPES: &str = "i8 i16 i32 i64 i128 isize u8 u16 u32 u64 u128 usize f32 f64 bool char str std Id NetId Tick Option ArrayVec String Result KoobNetwork Default TryFrom From Vec amper_core amper_koob amper_derive values records COMPATIBILITY";
/// `let NAME = ...` compares with these instead of making a variable.
const FIELDS: &str = "None Some Ok Err COMPATIBILITY";

fn word(list: &str, name: &str) -> bool {
    list.split_whitespace().any(|word| word == name)
}

fn plain(name: &str) -> bool {
    name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn identifier(name: &str) -> bool {
    plain(name) && !word(RESERVED, name)
}

/// Whether a name of the rules can be one in the generated code. `whole` is how an error calls it.
fn usable(whole: &str, name: &str, taken: &str) -> Result<(), String> {
    if !plain(name) {
        return Err(format!(
            "{whole} becomes a name in Rust, so it can only have letters from a to z, digits and _"
        ));
    }
    if word(RESERVED, name) || word(taken, name) {
        return Err(format!(
            "{name} already means something in Rust or Amper, so give {whole} another name in the rules"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn order(code: usize) -> Table {
        // Neither the comment nor the string declares anything.
        let text =
            "/*\ninterface Order\n*/\nconst s = \"type Order\"\ninterface Order { items: int }";
        Table::of(text, &[("Order", false, &[("items", &[code])])])
    }

    #[test]
    fn an_error_names_the_file_and_the_type_but_no_line() {
        let rules = Network::new("rules", &["Order"]);
        let mut table = order(0);
        for (code, cause) in [
            (8, "maps have no network encoding"),
            (7, "recursive network type Order"),
        ] {
            table = order(code);
            let error = rules.generate(&table).unwrap_err();
            assert_eq!(error, format!("rules/order.koob: Order.items: {cause}"));
        }
        // With more files it can't know which one it is.
        table.files.push(("rules/a.koob".into(), String::new()));
        let error = rules.generate(&table).unwrap_err();
        assert!(error.starts_with("rules: Order.items: "), "{error}");
    }

    #[test]
    fn a_type_of_koobs_library_never_stands_for_one_of_the_rules() {
        let input = Network::new("rules", &["Input"]);
        let int: &[(&str, &[usize])] = &[("x", &[0])];
        assert_eq!(
            input.generate(&order(0)).unwrap_err(),
            "rules/order.koob: the rules declare no type Input. Koob's own Input can't be sent \
             by itself: declare a type under another name"
        );
        // An imported file can have one too, and then the name means both.
        let table = Table::of("", &[("Input", false, int)]);
        assert_eq!(
            input.generate(&table).unwrap_err(),
            "rules/order.koob: Koob has a type Input of its own, so give yours another name"
        );
        let table = Table::of("", &[("Order", false, int), ("Order", false, int)]);
        assert_eq!(
            Network::new("rules", &["Order"])
                .generate(&table)
                .unwrap_err(),
            "rules/order.koob: 2 files declare a type Order, so give each its own name"
        );
        assert_eq!(
            Network::new("rules", &["Ordr"])
                .generate(&order(0))
                .unwrap_err(),
            "rules/order.koob: the rules declare no type Ordr, check the names for `network` \
             in the build script. One with type parameters can't be sent"
        );
        assert_eq!(
            Network::new("rules", &["Order"])
                .generate(&Table::of("", &[("Order", false, &[])]))
                .unwrap_err(),
            "rules/order.koob: Order has nothing to send, so give it a field in the rules or \
             leave it out"
        );
    }

    #[test]
    fn a_library_that_changed_says_what_to_mend() {
        let mut table = order(0);
        assert_eq!(table::starts_with_library(&table.records), Ok(()));
        table.records[1].name = "Touch".into();
        assert_eq!(
            table::starts_with_library(&table.records).unwrap_err(),
            "Koob's own types start with Input, Touch, and amper_koob_build expects Input, \
             Finger: change LIBRARY in its network/table.rs"
        );
    }

    #[test]
    fn names_that_rust_cannot_have_are_refused_with_what_to_do() {
        let error = |name: &str, cases, field: &str| {
            let table = Table::of("", &[(name, cases, &[(field, &[0])])]);
            let error = Network::new("rules", &[name]).generate(&table).err()?;
            Some(error.strip_prefix("rules/order.koob: ").unwrap().to_owned())
        };
        for name in [
            "u64", "i64", "bool", "f32", "str", "std", "records", "Vec", "Self", "Option",
        ] {
            assert_eq!(
                error(name, false, "x").unwrap(),
                format!(
                    "{name} already means something in Rust or Amper, so give {name} another name in the rules"
                )
            );
        }
        for field in ["None", "Some", "COMPATIBILITY", "move", "self"] {
            assert_eq!(
                error("Order", false, field).unwrap(),
                format!(
                    "{field} already means something in Rust or Amper, so give Order.{field} another name in the rules"
                )
            );
        }
        assert_eq!(error("Order", true, "None"), None);
        assert!(error("Order", true, "Self").is_some());
        assert_eq!(
            error("Order", true, "walk fast").unwrap(),
            "Order.walk fast becomes a name in Rust, so it can only have letters from a to z, digits and _"
        );
        assert_eq!(
            error("Box<int>", false, "x").unwrap(),
            "Box<int> has type parameters, so declare a type without them for the network"
        );
    }

    #[test]
    fn a_dotted_path_needs_the_type_of_its_record() {
        let table = Table::of("", &[("Order", false, &[("x", &[0]), ("press", &[0])])]);
        let bound = |paths| Network::new("rules", &["Order"]).bind("Order", "crate::Order", paths);
        let dotted = &[("x", "held.x")];
        let missing = "rules/order.koob: Order: the Rust type of `held` is missing, add \
                       .nested(\"Order\", \"held\", \"crate::...\")";
        assert_eq!(bound(dotted).generate(&table).unwrap_err(), missing);
        let source = bound(dotted)
            .nested("Order", "held", "crate::Held")
            .generate(&table)
            .unwrap();
        // Only a literal that names every field makes rustc notice one that is missing.
        let back = source.split_once("impl TryFrom<Order>").unwrap().1;
        assert!(back.contains("held: crate::Held {"), "{back}");
        assert!(
            !back.contains("default()") && !back.contains(".."),
            "{back}"
        );

        let unused = bound(dotted).nested("Order", "held", "crate::Held").nested(
            "Order",
            "hold",
            "crate::Held",
        );
        assert_eq!(
            unused.generate(&table).unwrap_err(),
            "rules/order.koob: Order: no path goes through `hold`"
        );
        let both =
            bound(&[("x", "held.x"), ("press", "held")]).nested("Order", "held", "crate::Held");
        assert_eq!(
            both.generate(&table).unwrap_err(),
            "rules/order.koob: Order: `held` is a number and a record"
        );
        let twice = bound(dotted).nested("Order", "held", "crate::Held").nested(
            "Order",
            "held",
            "crate::Other",
        );
        assert_eq!(
            twice.generate(&table).unwrap_err(),
            "rules/order.koob: Order: `held` has more than one type, so keep only one \
             .nested(\"Order\", \"held\", ...)"
        );
    }

    #[test]
    fn a_wrong_pair_in_bind_says_which_half_is_wrong() {
        let table = Table::of("", &[("Order", false, &[("x", &[0])])]);
        let error = |paths| {
            let rules = Network::new("rules", &["Order"]).bind("Order", "crate::Order", paths);
            rules.generate(&table).unwrap_err()
        };
        assert_eq!(
            error(&[("y", "held.y")]),
            "rules/order.koob: Order: the rules have no field y in it, check the pairs for \
             `bind` in the build script"
        );
        assert_eq!(
            error(&[("x", "held.0.x")]),
            "rules/order.koob: Order: `held.0.x` for x has to be names of fields in Rust with \
             dots between them, such as `held.move_x`"
        );
    }

    #[test]
    fn a_change_to_step_alone_changes_the_join() {
        let rules = Network::new("rules", &["Order"]);
        let mut table = order(0);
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

    #[test]
    fn the_fingerprint_knows_the_version_but_not_the_line_ends() {
        let files = |text: &str| vec![("rules/a.koob".to_owned(), text.to_owned())];
        let unix = fingerprint(&["1", "1"], &files("interface A {\n  x: int\n}\n"));
        let windows = fingerprint(&["1", "1"], &files("interface A {\r\n  x: int\r\n}\r\n"));
        assert_eq!(unix, windows);
        // Koob's version is the first one and Amper's the second.
        for versions in [["2", "1"], ["1", "2"]] {
            let other = fingerprint(&versions, &files("interface A {\n  x: int\n}\n"));
            assert_ne!(unix, other, "{versions:?}");
        }
    }
    /// The commit or version in a `Cargo.lock`.
    fn locked(lock: &str) -> &str {
        let (_, koob) = lock.split_once("name = \"koob\"\n").unwrap();
        let koob = koob.split("[[package]]").next().unwrap();
        let value = |key: &str| {
            let line = koob.lines().find_map(|line| line.strip_prefix(key));
            line.map(|line| line.trim_matches('"'))
        };
        let git = value("source = ").and_then(|source| source.strip_prefix("git+"));
        match git {
            Some(source) => source.split_once('#').unwrap().1,
            None => value("version = ").unwrap(),
        }
    }

    /// Fails when the workspace moves to another Koob: then `KOOB` has to follow.
    #[test]
    fn the_koob_in_the_fingerprint_is_the_one_in_use() {
        let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
        let lock = std::fs::read_to_string(lock).unwrap().replace("\r\n", "\n");
        assert_eq!(locked(&lock), KOOB);
    }

    #[test]
    fn a_pin_can_be_a_commit_or_a_version() {
        let lock = |source: &str| {
            format!(
                "[[package]]\nname = \"koob\"\nversion = \"0.1.3\"\nsource = \"{source}\"\n\n\
                 [[package]]\nname = \"other\"\nversion = \"9.0.0\"\n"
            )
        };
        assert_eq!(
            locked(&lock("git+https://example.com/koob?rev=ab#abcd")),
            "abcd"
        );
        assert_eq!(locked(&lock("registry+https://example.com/index")), "0.1.3");
    }
}
