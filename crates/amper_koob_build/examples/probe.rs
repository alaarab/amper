#![allow(clippy::all, missing_docs)]
//! probe FOLDER NAMES... [+rules] [Name=Rust=field:path,...] [Name@path@Rust]
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let names: Vec<&str> = a[1..].iter().filter(|n| *n != "+rules" && !n.contains('=') && !n.contains('@')).map(|s| s.as_str()).collect();
    let mut n = amper_koob_build::Network::new(&a[0], &names);
    for b in &a[1..] {
        if b.contains('=') {
            let p: Vec<&str> = b.split('=').collect();
            let paths: Vec<(&str, &str)> = p[2].split(',').filter(|s| !s.is_empty()).map(|s| s.split_once(':').unwrap()).collect();
            n = n.bind(p[0], p[1], Box::leak(paths.into_boxed_slice()));
        } else if b.contains('@') {
            let p: Vec<&str> = b.split('@').collect();
            n = n.nested(p[0], p[1], p[2]);
        }
    }
    if a.iter().any(|n| n == "+rules") { n = n.rules() }
    n.build()
}
