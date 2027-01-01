use super::{Binding, Field, Nested, Record, identifier};
use std::fmt::Write;

impl Record {
    pub fn emit(&self, shape: &Field, types: &[Vec<String>], out: &mut String) {
        let name = &self.name;
        let kind = if self.cases { "enum" } else { "struct" };
        let copy = if shape.copy { ", Copy" } else { "" };
        let derive = match (self.cases, shape.flat) {
            (false, _) => "Default, amper_derive::Wire, amper_derive::Delta",
            (true, true) => "Default, amper_derive::DeltaEnum",
            (true, false) if self.fields[0].1.is_empty() => "Default, amper_derive::Wire",
            (true, false) => "amper_derive::Wire",
        };
        if shape.flat {
            let mac = if self.cases { "cases" } else { "fields" };
            writeln!(out, "amper_koob::koob::{mac}! {{").unwrap();
        }
        let mut definition = String::new();
        writeln!(
            definition,
            "#[derive(Clone{copy}, Debug, PartialEq, {derive})]\npub {kind} {name} {{"
        )
        .unwrap();
        for (i, ((field, _), group)) in self.fields.iter().zip(types).enumerate() {
            if self.cases {
                if i == 0 && group.is_empty() {
                    definition.push_str("    #[default]\n");
                }
                writeln!(definition, "    {field}{},", args(group)).unwrap();
            } else {
                writeln!(definition, "    pub {field}: {},", group[0]).unwrap();
            }
        }
        definition.push_str("}\n");
        if shape.flat {
            out.push_str(&super::indent(&definition));
            out.push_str("}\n");
        } else {
            out.push_str(&definition);
            if self.cases {
                self.payload_delta(out);
            }
        }
        writeln!(out, "\nimpl KoobNetwork for {name} {{").unwrap();
        out.push_str("    fn to_koob(&self, script: &amper_koob::Script) -> Result<amper_koob::Value, String> {\n");
        if self.cases {
            if shape.flat {
                out.push_str("        let _ = script;\n");
            }
            out.push_str("        Ok(match self {\n");
            for (case, fields) in &self.fields {
                let vars = variables("v", fields.len());
                let values = vars
                    .iter()
                    .map(|v| format!("{v}.to_koob(script)?"))
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(out, "            Self::{case}{} => amper_koob::Value::Case({case:?}.into(), vec![{values}]),", args(&vars)).unwrap();
            }
            out.push_str("        })\n");
        } else {
            writeln!(out, "        let mut value = script.make({name:?})?;").unwrap();
            for (field, _) in &self.fields {
                writeln!(
                    out,
                    "        value.set({field:?}, self.{field}.to_koob(script)?)?;"
                )
                .unwrap();
            }
            out.push_str("        Ok(value)\n");
        }
        out.push_str(
            "    }\n\n    fn from_koob(value: amper_koob::Value) -> Result<Self, String> {\n",
        );
        if self.cases {
            writeln!(
                out,
                "        let (tag, fields) = amper_koob::network::case(value, {name:?}, &["
            )
            .unwrap();
            for (case, fields) in &self.fields {
                writeln!(out, "            ({case:?}, {}),", fields.len()).unwrap();
            }
            out.push_str("        ])?;\n        Ok(match (tag.as_str(), fields.as_slice()) {\n");
            for (case, fields) in &self.fields {
                let vars = variables("v", fields.len());
                let values: Vec<_> = vars
                    .iter()
                    .map(|v| format!("KoobNetwork::from_koob({v}.clone())?"))
                    .collect();
                writeln!(
                    out,
                    "            ({case:?}, [{}]) => Self::{case}{},",
                    vars.join(", "),
                    args(&values)
                )
                .unwrap();
            }
            writeln!(
                out,
                "            _ => return Err(\"invalid {name} case\".into()),\n        }})"
            )
            .unwrap();
        } else {
            writeln!(out, "        let object = amper_koob::network::object(value, {name:?})?;\n        Ok(Self {{").unwrap();
            for (field, _) in &self.fields {
                writeln!(
                    out,
                    "            {field}: KoobNetwork::from_koob(object.get({field:?})?)?,"
                )
                .unwrap();
            }
            out.push_str("        })\n");
        }
        out.push_str("    }\n}\n\n");
    }

    // The engine's DeltaEnum only handles fieldless cases. A change sends the
    // active case in full, so a switch never needs a baseline of the new kind.
    fn payload_delta(&self, out: &mut String) {
        let name = &self.name;
        let (first, fields) = &self.fields[0];
        // Clippy wants a case without fields to be derived.
        if !fields.is_empty() {
            let defaults = vec!["Default::default()".to_string(); fields.len()];
            writeln!(
                out,
                "impl Default for {name} {{\n    fn default() -> Self {{ Self::{first}{} }}\n}}",
                args(&defaults)
            )
            .unwrap();
        }
        writeln!(out, "impl amper_core::wire::Delta for {name} {{").unwrap();
        out.push_str("    const SCHEMA: u64 = <Self as amper_core::wire::Wire>::SCHEMA;\n\n    fn same(&self, base: &Self) -> bool {\n        match (self, base) {\n");
        for (case, fields) in &self.fields {
            let a = args(&variables("a", fields.len()));
            let b = args(&variables("b", fields.len()));
            let same = if fields.is_empty() {
                "true".into()
            } else {
                (0..fields.len())
                    .map(|i| format!("amper_core::wire::Delta::same(a{i}, b{i})"))
                    .collect::<Vec<_>>()
                    .join(" && ")
            };
            writeln!(
                out,
                "            (Self::{case}{a}, Self::{case}{b}) => {same},"
            )
            .unwrap();
        }
        if self.fields.len() > 1 {
            out.push_str("            _ => false,\n");
        }
        out.push_str("        }
    }

    fn write_change(&self, _: &Self, w: &mut amper_core::wire::BitWriter<'_>, cx: &amper_core::wire::WireCx) -> Result<(), amper_core::wire::Full> {
        amper_core::wire::Wire::write(self, w, cx)
    }

    fn read_change(_: &Self, r: &mut amper_core::wire::BitReader<'_>, cx: &amper_core::wire::WireCx) -> Result<Self, amper_core::wire::Bad> {
        amper_core::wire::Wire::read(r, cx)
    }
}
");
    }
}

fn variables(prefix: &str, n: usize) -> Vec<String> {
    (0..n).map(|i| format!("{prefix}{i}")).collect()
}

fn args(values: &[String]) -> String {
    if values.is_empty() {
        String::new()
    } else {
        format!("({})", values.join(", "))
    }
}

impl Binding<'_> {
    pub fn emit(
        &self,
        record: &Record,
        nested: &[Nested<'_>],
        out: &mut String,
    ) -> Result<(), String> {
        let Self { name, rust, paths } = self;
        if record.cases || record.fields.iter().any(|(_, types)| types != &[0]) {
            return Err("an existing record must have only int fields".into());
        }
        for &(field, path) in *paths {
            if !record.fields.iter().any(|f| f.0 == field) {
                return Err(format!(
                    "the rules have no field {field} in it, check the pairs for `bind` in the \
                     build script"
                ));
            }
            if !path.split('.').all(identifier) {
                return Err(format!(
                    "`{path}` for {field} has to be names of fields in Rust with dots between \
                     them, such as `held.move_x`"
                ));
            }
        }
        let mut used = std::collections::BTreeSet::new();
        let mut fields = Vec::new();
        writeln!(out, "impl From<{rust}> for {name} {{\n    fn from(value: {rust}) -> Self {{\n        Self {{").unwrap();
        for (field, _) in &record.fields {
            let path = paths
                .iter()
                .find(|p| p.0 == field)
                .map_or_else(|| snake(field), |p| p.1.into());
            if !path.split('.').all(identifier)
                || !used.insert(path.clone())
                || paths.iter().filter(|p| p.0 == field).count() > 1
            {
                return Err(format!("invalid or duplicate binding {field} -> {path}"));
            }
            writeln!(out, "            {field}: i64::from(value.{path}),").unwrap();
            fields.push((path, field.as_str()));
        }
        out.push_str("        }\n    }\n}\n\n");
        let nested: Vec<_> = nested.iter().filter(|n| n.name == *name).collect();
        for Nested { path, .. } in &nested {
            let inside = format!("{path}.");
            if !fields.iter().any(|f| f.0.starts_with(&inside)) {
                return Err(format!("no path goes through `{path}`"));
            }
            if nested.iter().filter(|n| n.path == *path).count() > 1 {
                return Err(format!(
                    "`{path}` has more than one type, so keep only one .nested(\"{name}\", \"{path}\", ...)"
                ));
            }
        }
        writeln!(
            out,
            "impl TryFrom<{name}> for {rust} {{
    type Error = String;

    fn try_from(value: {name}) -> Result<Self, String> {{
        Ok(Self {{{}
        }})
    }}
}}
",
            self.literal("", &fields, &nested, 3)?
        )
        .unwrap();
        Ok(())
    }

    /// The fields of the Rust record at `prefix`, which is empty or ends with a dot. It is a
    /// literal without a default, so rustc refuses it if a field is missing.
    fn literal(
        &self,
        prefix: &str,
        fields: &[(String, &str)],
        nested: &[&Nested<'_>],
        depth: usize,
    ) -> Result<String, String> {
        let Self { name, .. } = self;
        let space = "    ".repeat(depth);
        let mut out = format!(" // Each field of this record needs one of {name} in the rules.");
        let mut done = Vec::new();
        for (path, field) in fields {
            let Some(rest) = path.strip_prefix(prefix) else {
                continue;
            };
            let first = rest.split('.').next().unwrap_or(rest);
            if first == rest {
                write!(out, "\n{space}{first}: value.{field}.try_into().map_err(|_| \"{name}.{field} out of range\".to_string())?,").unwrap();
                continue;
            }
            if done.contains(&first) {
                continue;
            }
            done.push(first);
            let at = format!("{prefix}{first}");
            if fields.iter().any(|f| f.0 == at) {
                return Err(format!("`{at}` is a number and a record"));
            }
            let Some(Nested { rust, .. }) = nested.iter().find(|n| n.path == at) else {
                return Err(format!(
                    "the Rust type of `{at}` is missing, add .nested(\"{name}\", \"{at}\", \"crate::...\")"
                ));
            };
            let inner = self.literal(&format!("{at}."), fields, nested, depth + 1)?;
            write!(out, "\n{space}{first}: {rust} {{{inner}\n{space}}},").unwrap();
        }
        Ok(out)
    }
}

fn snake(field: &str) -> String {
    let mut name = String::new();
    for c in field.chars() {
        if c.is_ascii_uppercase() && !name.is_empty() {
            name.push('_');
        }
        name.push(c.to_ascii_lowercase());
    }
    name
}
