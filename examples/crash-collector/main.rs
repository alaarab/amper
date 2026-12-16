//! Bind only to loopback. Expose POST /reports through a TLS reverse proxy.
use amper_crash::LIMIT;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};
use tiny_http::{Header, Method, Request, Response};

use amper_crash::valid_report as valid;
fn handle(mut req: Request, root: &Path, auth: &str) -> io::Result<()> {
    let reject = |req: Request, status| req.respond(Response::empty(status));
    if req.method() == &Method::Post && req.url() == "/reports" {
        let Some(name) = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("X-Amper-Report"))
            .map(|h| h.value.as_str().to_owned())
            .filter(|n| valid(n) && !n.ends_with(".trace"))
        else {
            return reject(req, 400);
        };
        let mut data = Vec::new();
        req.as_reader().take(LIMIT + 1).read_to_end(&mut data)?;
        if data.len() as u64 > LIMIT {
            return reject(req, 413);
        }
        let path = root.join(name);
        if path.exists() {
            return reject(req, if fs::read(path)? == data { 200 } else { 409 });
        }
        let tmp = path.with_extension("tmp");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(tmp, path)?;
        return reject(req, 201);
    }
    if !req
        .headers()
        .iter()
        .any(|h| h.field.equiv("Authorization") && h.value.as_str() == auth)
    {
        return req.respond(
            Response::empty(401).with_header(
                Header::from_bytes("WWW-Authenticate", "Basic realm=reports").unwrap(),
            ),
        );
    }
    if req.method() == &Method::Delete {
        let Some(name) = req.url().strip_prefix('/').filter(|n| valid(n)) else {
            return reject(req, 400);
        };
        let path = root.join(name);
        let trace = path.with_extension("trace");
        fs::remove_file(path)?;
        if (name.ends_with(".dmp") || name.ends_with(".panic")) && trace.exists() {
            fs::remove_file(trace)?
        }
        return reject(req, 204);
    }
    if req.method() != &Method::Get {
        return reject(req, 404);
    }
    let mut html = String::from(
        "<!doctype html><meta charset=utf-8><title>Playtest reports</title><style>body{font:16px system-ui;background:#111923;color:#edf4fa;margin:5%}a{color:#82d9ff}pre{white-space:pre-wrap}li{padding:8px}</style><h1>Playtest reports</h1>",
    );
    if req.url() == "/" {
        let mut names = fs::read_dir(root)?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|s| valid(s))
            .collect::<Vec<_>>();
        names.sort();
        html.push_str(&format!("{} saved<ul>", names.len()));
        for name in names.into_iter().rev().take(500) {
            html.push_str(&format!("<li><a href='/{name}'>{name}</a></li>"))
        }
        html.push_str("</ul>");
    } else {
        let Some(name) = req.url().strip_prefix('/') else {
            return reject(req, 404);
        };
        if !valid(name) {
            return reject(req, 404);
        }
        let Ok(data) = fs::read(root.join(name)) else {
            return reject(req, 404);
        };
        if name.ends_with(".dmp") {
            return req
                .respond(Response::from_data(data).with_header(
                    Header::from_bytes("Content-Disposition", "attachment").unwrap(),
                ));
        }
        let body = String::from_utf8_lossy(&data)
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        html.push_str(&format!("<a href='/'>All reports</a><pre>{body}</pre>"));
    }
    req.respond(
        Response::from_string(html)
            .with_header(Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap())
            .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
    )
}
fn main() -> io::Result<()> {
    let root = Path::new("reports");
    let token = std::env::var("AMPER_VIEW_AUTH").map_err(io::Error::other)?;
    if token.len() < 20 {
        return Err(io::Error::other(
            "set AMPER_VIEW_AUTH to base64 of user:password",
        ));
    }
    let auth = format!("Basic {token}");
    amper_crash::Inbox::open(root, &"0".repeat(64))?;
    let server = tiny_http::Server::http("127.0.0.1:8787").map_err(io::Error::other)?;
    for req in server.incoming_requests() {
        if let Err(err) = handle(req, root, &auth) {
            eprintln!("{err}")
        }
    }
    Ok(())
}

#[test]
fn report_names_are_confined() {
    let hash = "f".repeat(64);
    assert!(valid(&format!("{hash}-1-2-3.dmp")));
    for bad in ["../x.panic", "<script>.event", "1.tmp", "1.dmp/../2.dmp"] {
        assert!(!valid(&format!("{hash}-{bad}")))
    }
}
