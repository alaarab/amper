//! Build the offline editor index on stable Rust, including feature-gated APIs.
use quote::ToTokens;
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};
use syn::{Attribute, Expr, Item, Lit, Meta, Visibility};

type Index = BTreeMap<String, (String, String, String)>;
fn public(v: &Visibility) -> bool {
    matches!(v, Visibility::Public(_))
}
fn docs(attrs: &[Attribute]) -> String {
    attrs
        .iter()
        .filter_map(|a| {
            if a.path().is_ident("doc")
                && let Meta::NameValue(n) = &a.meta
                && let Expr::Lit(l) = &n.value
                && let Lit::Str(s) = &l.lit
            {
                Some(s.value().trim().to_owned())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn add(
    index: &mut Index,
    path: &str,
    name: impl std::fmt::Display,
    kind: &str,
    sig: impl ToTokens,
    attrs: &[Attribute],
) {
    let key = format!("{path}::{name}");
    let doc = docs(attrs);
    if !doc.is_empty() || !index.contains_key(&key) {
        index.insert(
            key,
            (
                kind.into(),
                sig.to_token_stream()
                    .to_string()
                    .replace(" :: ", "::")
                    .replace(" ,", ",")
                    .replace(" : ", ": "),
                doc,
            ),
        );
    }
}
fn fields(index: &mut Index, path: &str, fields: &syn::Fields, variant: bool) {
    for (i, f) in fields.iter().enumerate() {
        if variant || public(&f.vis) {
            add(
                index,
                path,
                f.ident
                    .as_ref()
                    .map_or_else(|| i.to_string(), ToString::to_string),
                "Field",
                &f.ty,
                &f.attrs,
            )
        }
    }
}
// The script crate exports signatures as strings. Unknown commands remain
// empty so coverage catches an API addition without a description.
fn script_doc(command: &str) -> &'static str {
    match command {
        "export" => "Declare an editable signed integer and its initial value.",
        "vector" => "Declare a three-component vector. Example: vector offset 0 1 0.",
        "color" => "Declare an RGBA color. Example: color tint 1 0.5 0 1.",
        "flag" => "Declare a Boolean switch. Example: flag active true.",
        "bind" => "Copy an exported property to a matching existing component field.",
        "start" => "Run the block on tick zero. Close it with end.",
        "with" => "Run the block for entities with this component. Close it with end.",
        "set" => "Replace the value of an integer.",
        "add" => "Add to an integer, saturating at the integer limits.",
        "move" => "Move along an axis in millimetres.",
        "input" => "Store a host action value in an integer.",
        "query" => "Count entities with the component and store the count in an integer.",
        "spawn" => "Create an entity at the current transform with the specified component.",
        "read" => "Read an integer field into a script variable.",
        "write" => "Create or update an integer field on this entity.",
        "every" => "Run on tick zero and on multiples of the specified tick interval.",
        "if" => "Compare two integers. Close the conditional block with end.",
        "event" => "Run a block when the named signal arrives.",
        "end" => "Close the innermost block.",
        "emit" => "Send a signal to all scripts for the next tick.",
        "impulse" => "Request a physics impulse on the specified axis from the host.",
        "animate" => "Request an animation clip from the host.",
        "audio" => "Request a sound from the host.",
        "Vec2" | "Vec3" => "Construct a vector from its coordinates.",
        "Color" => "Make a colour from red, green, blue and alpha.",
        "Quat" => "Construct a quaternion rotation.",
        "actor.position" => "Read the current actor position.",
        "actor.get" => "Read a field from a component.",
        "actor.set" => "Update a field on the current actor.",
        "translate" => "Move the current actor by a vector.",
        "despawn" => "Remove an entity from the scene.",
        "play" => "Start an animation clip.",
        "blend" => "Crossfade to a clip over the given seconds.",
        "spatial" => "Play a sound at a world position.",
        "stop" => "Stop a named sound.",
        "scene" => "Request a scene change from the host.",
        "connect" => "Register a function to receive a signal.",
        "timer" => "Schedule a signal after a number of ticks.",
        "random" => "Draw a value from the seeded random generator.",
        "raycast" => "Cast a ray in the attached physics world.",
        "move_and_slide" => "Move a character and slide along obstacles.",
        "ready" => "Initialize an actor before its first update.",
        "process" | "physics_process" => "Run an update with a time step in seconds.",
        "on_input" => "Handle an active input action.",
        _ => "",
    }
}
// Keep the command reference available in checkouts without the script editor.
// Once the script crate is present, its API table replaces these signatures.
const SCRIPT_SIGNATURES: &[&str] = &[
    "export name integer",
    "vector property float float float",
    "color property channel channel channel channel",
    "flag property boolean",
    "bind property component field",
    "start",
    "with component",
    "set name value",
    "add name value",
    "move axis value",
    "input action name",
    "query component name",
    "spawn component",
    "read component field name",
    "write component field value",
    "every ticks",
    "if name operator value",
    "event signal",
    "end",
    "emit signal",
    "impulse axis value",
    "animate clip",
    "audio sound",
];

fn command(index: &mut Index, sig: &str) {
    let name = sig
        .trim_start_matches("fn ")
        .split(['(', ' '])
        .next()
        .unwrap();
    index.insert(
        format!("Script::{name}"),
        ("Script".into(), sig.into(), script_doc(name).into()),
    );
}

fn supplement(index: &mut Index) {
    for line in fs::read_to_string("editor-help.tsv").unwrap().lines() {
        let (path, body) = line.split_once('\t').expect("help path and description");
        if let Some((_, _, doc)) = index.get_mut(path)
            && doc.is_empty()
        {
            *doc = body.into();
        }
    }
    if !Path::new("../amper_script/src/lib.rs").exists() {
        for sig in SCRIPT_SIGNATURES {
            command(index, sig);
        }
    }
    for (path, body) in [
        (
            "amper_edit::Transform",
            "A scene entity's local pose relative to its parent. Points are scaled along local axes, rotated, then translated. Use affine to combine these operations.",
        ),
        (
            "amper_edit::Transform::affine",
            "Build an Affine3A from the local scale, rotation and translation. This does not apply the parent transform.",
        ),
        (
            "amper_edit::Transform::rotation",
            "Unit quaternion for the local orientation. Use Quat::IDENTITY for no rotation.",
        ),
        (
            "amper_edit::Transform::scale",
            "Separate multipliers for the local X, Y and Z axes. Vec3::ONE preserves the original size.",
        ),
        (
            "amper_edit::Transform::translation",
            "Position of the local origin in the parent coordinate system.",
        ),
    ] {
        if let Some((_, _, doc)) = index.get_mut(path)
            && doc.is_empty()
        {
            *doc = body.into();
        }
    }
}
fn items(index: &mut Index, path: &str, list: &[Item]) {
    for item in list {
        match item {
            Item::Struct(s) if public(&s.vis) => {
                add(index, path, &s.ident, "Struct", &s.generics, &s.attrs);
                fields(index, &format!("{path}::{}", s.ident), &s.fields, false);
            }
            Item::Enum(e) if public(&e.vis) => {
                add(index, path, &e.ident, "Enum", &e.generics, &e.attrs);
                let p = format!("{path}::{}", e.ident);
                for v in &e.variants {
                    add(index, &p, &v.ident, "Variant", &v.fields, &v.attrs);
                    fields(index, &format!("{p}::{}", v.ident), &v.fields, true);
                }
            }
            Item::Union(u) if public(&u.vis) => {
                add(index, path, &u.ident, "Union", &u.generics, &u.attrs);
                fields(
                    index,
                    &format!("{path}::{}", u.ident),
                    &syn::Fields::Named(u.fields.clone()),
                    false,
                );
            }
            Item::Fn(f) if public(&f.vis) => {
                add(index, path, &f.sig.ident, "Function", &f.sig, &f.attrs)
            }
            Item::Type(t) if public(&t.vis) => add(index, path, &t.ident, "Type", &t.ty, &t.attrs),
            Item::Static(s) if public(&s.vis) => {
                add(index, path, &s.ident, "Static", &s.ty, &s.attrs)
            }
            Item::Const(c) if public(&c.vis) => {
                add(index, path, &c.ident, "Constant", &c.ty, &c.attrs);
                if path == "amper_script::api"
                    && c.ident == "API"
                    && let Expr::Reference(r) = &*c.expr
                    && let Expr::Array(a) = &*r.expr
                {
                    for entry in &a.elems {
                        if let Expr::Lit(l) = entry
                            && let Lit::Str(s) = &l.lit
                        {
                            command(index, &s.value());
                        }
                    }
                }
            }
            Item::Mod(m) => {
                if let Some((_, children)) = &m.content
                    && m.ident != "tests"
                {
                    items(index, &format!("{path}::{}", m.ident), children)
                }
            }
            Item::Macro(m)
                if matches!(path, "amper_ui" | "amper_client_core")
                    && m.mac.path.is_ident("ids") =>
            {
                let ids = m
                    .mac
                    .parse_body_with(
                        syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated,
                    )
                    .unwrap();
                for id in ids {
                    let what = match id.to_string().as_str() {
                        "RigId" => "rig",
                        "SocketId" => "socket",
                        "LayerId" => "animation layer",
                        "MarkerId" => "animation marker",
                        "ScreenId" => "screen",
                        "SlotId" => "slot",
                        "NodeRef" => "node",
                        "TextRef" => "text run",
                        "StyleId" => "style",
                        _ => "",
                    };
                    let body = if what.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "A compact identifier for a {what}. Use the value supplied by the owning system."
                        )
                    };
                    index.insert(
                        format!("{path}::{id}::0"),
                        (
                            "Field".into(),
                            "u32".into(),
                            "Raw numeric identifier.".into(),
                        ),
                    );
                    index.insert(
                        format!("{path}::{id}"),
                        ("Struct".into(), format!("pub struct {id}(pub u32)"), body),
                    );
                }
            }
            Item::Macro(m)
                if m.ident.as_ref().is_some_and(|n| n == "queries")
                    && path == "amper_core::ability" =>
            {
                // Read the generic impl in the template, keeping both numeric
                // specializations under their shared Footprint owner.
                let tokens = m
                    .mac
                    .tokens
                    .to_string()
                    .replace("$ p", "P")
                    .replace("$ s", "S")
                    .replace("$ wide", "Wide")
                    .replace("$ v", "convert");
                if let Some((_, body)) = tokens.split_once("=>") {
                    let template = body.trim().trim_end_matches(';').trim();
                    let block: syn::Block = syn::parse_str(template).unwrap();
                    for stmt in block.stmts {
                        if let syn::Stmt::Item(item) = stmt {
                            items(index, path, &[item]);
                        }
                    }
                }
            }
            Item::Macro(m) if m.attrs.iter().any(|a| a.path().is_ident("macro_export")) => {
                if let Some(id) = &m.ident {
                    add(index, path, id, "Macro", id, &m.attrs)
                }
            }
            Item::Impl(i) if i.trait_.is_none() => {
                let syn::Type::Path(t) = &*i.self_ty else {
                    continue;
                };
                let p = format!("{path}::{}", t.path.segments.last().unwrap().ident);
                for member in &i.items {
                    match member {
                        syn::ImplItem::Fn(f) if public(&f.vis) => {
                            add(index, &p, &f.sig.ident, "Method", &f.sig, &f.attrs)
                        }
                        syn::ImplItem::Const(c) if public(&c.vis) => {
                            add(index, &p, &c.ident, "Constant", &c.ty, &c.attrs)
                        }
                        _ => {}
                    }
                }
            }
            Item::Trait(t) if public(&t.vis) => {
                add(index, path, &t.ident, "Trait", &t.generics, &t.attrs);
                let p = format!("{path}::{}", t.ident);
                for member in &t.items {
                    match member {
                        syn::TraitItem::Fn(f) => add(
                            index,
                            &p,
                            &f.sig.ident,
                            if f.default.is_none() {
                                "Required method"
                            } else {
                                "Method"
                            },
                            &f.sig,
                            &f.attrs,
                        ),
                        syn::TraitItem::Const(c) => {
                            add(index, &p, &c.ident, "Constant", &c.ty, &c.attrs)
                        }
                        syn::TraitItem::Type(t) => {
                            add(index, &p, &t.ident, "Type", &t.bounds, &t.attrs)
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}
type Exports = BTreeMap<String, String>;
fn module_exports(map: &mut Exports, path: &str, list: &[Item]) {
    for item in list {
        match item {
            Item::Use(u) if public(&u.vis) => exports(map, path, &format!("{path}::"), &u.tree),
            Item::Mod(m) if public(&m.vis) => {
                if let Some((_, children)) = &m.content {
                    module_exports(map, &format!("{path}::{}", m.ident), children)
                }
            }
            _ => {}
        }
    }
}
fn exports(map: &mut Exports, root: &str, prefix: &str, tree: &syn::UseTree) {
    match tree {
        syn::UseTree::Path(p) => {
            let next = match p.ident.to_string().as_str() {
                "crate" => format!("{}::", root.split("::").next().unwrap()),
                "self" => prefix.into(),
                "super" => format!(
                    "{}::",
                    prefix.trim_end_matches("::").rsplit_once("::").unwrap().0
                ),
                name if name.starts_with("amper_") => format!("{name}::"),
                name => format!("{prefix}{name}::"),
            };
            exports(map, root, &next, &p.tree)
        }
        syn::UseTree::Group(g) => {
            for t in &g.items {
                exports(map, root, prefix, t)
            }
        }
        syn::UseTree::Name(n) => {
            map.insert(
                format!("{prefix}{}", n.ident),
                format!("{root}::{}", n.ident),
            );
        }
        syn::UseTree::Rename(n) if n.ident.to_string().starts_with("amper_") => {
            map.insert(n.ident.to_string(), format!("{root}::{}", n.rename));
        }
        syn::UseTree::Rename(n) => {
            map.insert(
                format!("{prefix}{}", n.ident),
                format!("{root}::{}", n.rename),
            );
        }
        syn::UseTree::Glob(_) => {
            map.insert(format!("{prefix}*"), root.into());
        }
    }
}
// Inherent impls may live in a child module or a sibling source file.
fn resolve_owners(index: &mut Index, map: &mut Exports) {
    let mut types: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for (path, (kind, _, _)) in index.iter() {
        if matches!(kind.as_str(), "Struct" | "Enum" | "Trait" | "Union") {
            types
                .entry((
                    path.split("::").next().unwrap(),
                    path.rsplit("::").next().unwrap(),
                ))
                .or_default()
                .push(path);
        }
    }
    let mut moves = Vec::new();
    for (path, (kind, _, _)) in index.iter() {
        if !matches!(kind.as_str(), "Method" | "Constant") {
            continue;
        }
        let (owner, name) = path.rsplit_once("::").unwrap();
        if index.contains_key(owner) {
            continue;
        }
        let Some((module, ty)) = owner.rsplit_once("::") else {
            continue;
        };
        if let Some(options) = types.get(&(module.split("::").next().unwrap(), ty)) {
            let found = options
                .iter()
                .filter(|p| {
                    let parent = p.rsplit_once("::").unwrap().0;
                    module == parent
                        || module
                            .strip_prefix(parent)
                            .is_some_and(|s| s.starts_with("::"))
                })
                .max_by_key(|p| p.len())
                .or_else(|| (options.len() == 1).then(|| &options[0]));
            if let Some(actual) = found {
                moves.push((path.clone(), format!("{actual}::{name}")))
            }
        }
    }
    for (from, to) in moves {
        let item = index.remove(&from).unwrap();
        index.entry(to).or_insert(item);
    }
    for (glob, root) in map.clone() {
        if let Some(prefix) = glob.strip_suffix('*') {
            for key in index
                .range(prefix.to_string()..)
                .map(|(k, _)| k)
                .take_while(|k| k.starts_with(prefix))
            {
                let name = &key[prefix.len()..];
                if !name.contains("::") {
                    let target = format!("{root}::{name}");
                    let local = root.split("::").next() == prefix.split("::").next();
                    if local {
                        map.insert(key.clone(), target);
                    } else {
                        map.entry(key.clone()).or_insert(target);
                    }
                }
            }
        }
    }
}
fn walk(map: &mut Exports, index: &mut Index, root: &Path, dir: &Path, krate: &str) {
    for entry in fs::read_dir(dir).unwrap() {
        let file = entry.unwrap().path();
        let stem = file.file_stem().unwrap().to_str().unwrap();
        if file.is_dir() {
            if !matches!(stem, "tests" | "bin") {
                walk(map, index, root, &file, krate)
            }
            continue;
        }
        let source = || fs::read_to_string(&file).unwrap();
        let relative = file.strip_prefix(root).unwrap();
        match file.extension().and_then(|s| s.to_str()) {
            Some("md") if krate == "Book" && stem != "SUMMARY" => {
                let body = source();
                let title = body
                    .lines()
                    .find_map(|l| l.strip_prefix("# "))
                    .unwrap_or(stem);
                index.insert(
                    format!("Book::{}::{title}", relative.display()),
                    ("Book".into(), String::new(), body),
                );
            }
            Some("rs") if !matches!(stem, "tests" | "main") => {
                let mut path = krate.to_string();
                for part in relative.with_extension("").iter() {
                    let part = part.to_str().unwrap();
                    if !matches!(part, "lib" | "mod") {
                        path.push_str("::");
                        path.push_str(part)
                    }
                }
                let ast = syn::parse_file(&source())
                    .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
                module_exports(map, &path, &ast.items);
                items(index, &path, &ast.items)
            }
            _ => {}
        }
    }
}
fn main() {
    // The index only feeds the editor. Without it a change elsewhere must not rebuild this crate.
    if env::var_os("CARGO_FEATURE_EDITOR").is_none() {
        println!("cargo:rerun-if-changed=build.rs");
        return;
    }
    let mut index = Index::new();
    let mut map = Exports::new();
    for entry in fs::read_dir("..").unwrap() {
        let dir = entry.unwrap().path();
        let src = dir.join("src");
        if src.is_dir() {
            println!("cargo:rerun-if-changed={}", src.display());
            walk(
                &mut map,
                &mut index,
                &src,
                &src,
                dir.file_name().unwrap().to_str().unwrap(),
            );
        }
    }
    resolve_owners(&mut index, &mut map);
    println!("cargo:rerun-if-changed=editor-help.tsv");
    supplement(&mut index);
    let book = Path::new("../../book/src");
    println!("cargo:rerun-if-changed={}", book.display());
    walk(&mut map, &mut index, book, book, "Book");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("exports.json"), serde_json::to_vec(&map).unwrap()).unwrap();
    let missing = index
        .iter()
        .filter(|(_, (_, _, d))| d.trim().is_empty())
        .map(|(k, _)| format!("{k}\n"))
        .collect::<String>();
    fs::write(out.join("missing.txt"), missing).unwrap();
    fs::write(out.join("help.json"), serde_json::to_vec(&index).unwrap()).unwrap();
}
