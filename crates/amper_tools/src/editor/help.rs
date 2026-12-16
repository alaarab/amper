//! Search the reference bundled by build.rs. Only re-rank after an edit.
use super::*;
use amper_client::ui::DevOverlay;
use std::{collections::BTreeMap, sync::LazyLock};

// Script panels run inside the editor draw pass. Defer navigation until
// the next frame so it does not replace an overlay while it is being drawn.
thread_local! {
    static REQUEST: std::cell::Cell<Option<String>> = const {std::cell::Cell::new(None)};
}

/// Queue a jump to a command in the embedded script API.
pub fn script_help(command: &str) {
    REQUEST.set(Some(format!("Script::{command}")));
}

fn field(component: &str, key: &str) -> Option<&'static Page> {
    let suffix = format!("::{component}::{key}").to_lowercase();
    let mut matches = PAGES
        .iter()
        .filter(|p| p.kind == "Field" && p.qualified.ends_with(&suffix));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}
pub(super) fn field_doc(component: &str, key: &str) -> Option<&'static str> {
    field(component, key)
        .map(|p| p.body.as_str())
        .filter(|doc| !doc.is_empty())
}
pub(super) fn field_path(component: &str, key: &str) -> Option<&'static str> {
    field(component, key).map(|p| p.path.as_str())
}
fn exported(path: &str, map: &BTreeMap<String, String>) -> String {
    let mut prefix = path;
    loop {
        if let Some(alias) = map.get(prefix) {
            return format!("{alias}{}", &path[prefix.len()..]);
        }
        let Some((parent, _)) = prefix.rsplit_once("::") else {
            return path.into();
        };
        prefix = parent;
    }
}
struct Page {
    api: String,
    alias: String,
    path: String,
    title: String,
    kind: String,
    signature: String,
    body: String,
    name: String,
    qualified: String,
    text: String,
}
static PAGES: LazyLock<Vec<Page>> = LazyLock::new(|| {
    let index: BTreeMap<String, (String, String, String)> =
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/help.json"))).unwrap();
    let map: BTreeMap<String, String> =
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/exports.json"))).unwrap();
    index
        .into_iter()
        .map(|(path, (kind, signature, body))| {
            let title = path.rsplit("::").next().unwrap().to_owned();
            let api = exported(&path, &map);
            let alias = exported(&api, &map).to_lowercase();
            let api = if api.split("::").next() == path.split("::").next() {
                api
            } else {
                path.clone()
            };
            Page {
                api,
                alias,
                name: title.to_lowercase(),
                qualified: path.to_lowercase(),
                text: format!("{signature} {body}").to_lowercase(),
                path,
                title,
                kind,
                signature,
                body,
            }
        })
        .collect()
});

fn search(query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    let mut hits = Vec::new();
    for (i, p) in PAGES.iter().enumerate() {
        let rank = if q.is_empty() {
            if p.kind == "Book" { 0 } else { 1 }
        } else if p.name == q
            || p.qualified == q
            || p.alias == q
            || (q.contains("::") && p.api.eq_ignore_ascii_case(&q))
        {
            0
        } else if p.name.starts_with(&q) {
            1
        } else if p.name.contains(&q) {
            2
        } else if p.qualified.contains(&q) || p.alias.contains(&q) {
            3
        } else if p.text.contains(&q) {
            4
        } else {
            continue;
        };
        let member = matches!(p.kind.as_str(), "Field" | "Method" | "Variant");
        hits.push((rank, member, p.name.len(), i));
    }
    hits.sort_unstable();
    hits.into_iter().map(|(_, _, _, i)| i).collect()
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        let mut count = 0;
        for word in paragraph.split_whitespace() {
            if count > 0 && count + 1 + word.chars().count() > width {
                lines.push(std::mem::take(&mut line));
                count = 0;
            }
            if count > 0 {
                line.push(' ');
                count += 1
            }
            for c in word.chars() {
                if count >= width {
                    lines.push(std::mem::take(&mut line));
                    count = 0
                }
                line.push(c);
                count += 1
            }
        }
        lines.push(line);
    }
    lines
}

fn target(page: &Page) -> String {
    if page.kind == "Book" {
        return format!(
            "book/{}.html",
            page.path
                .split("::")
                .nth(1)
                .unwrap()
                .trim_end_matches(".md")
        );
    }
    if page.kind == "Script" {
        if PAGES
            .iter()
            .any(|p| p.path.starts_with("Book::scripting.md::"))
        {
            return format!("book/scripting.html#:~:text={}", page.title);
        }
        return "book/help.html#script-commands".into();
    }
    let mut owner = page;
    let mut anchor = String::new();
    if let Some((parent, _)) = page.path.rsplit_once("::")
        && let Ok(i) = PAGES.binary_search_by(|p| p.path.as_str().cmp(parent))
    {
        let tag = match page.kind.as_str() {
            "Required method" => "tymethod",
            "Method" => "method",
            "Field" => "structfield",
            "Variant" => "variant",
            "Constant" => "associatedconstant",
            "Type" => "associatedtype",
            _ => "",
        };
        if page.kind == "Field"
            && PAGES[i].kind == "Variant"
            && let Some((path, _)) = parent.rsplit_once("::")
            && let Ok(j) = PAGES.binary_search_by(|p| p.path.as_str().cmp(path))
        {
            owner = &PAGES[j];
            anchor = format!("#variant.{}.field.{}", PAGES[i].title, page.title);
        } else if !tag.is_empty() {
            owner = &PAGES[i];
            anchor = format!("#{tag}.{}", page.title)
        }
    }
    let (module, name) = owner.api.rsplit_once("::").unwrap();
    let kind = match owner.kind.as_str() {
        "Function" => "fn",
        "Constant" => "constant",
        _ => &owner.kind,
    };
    format!(
        "doc/{}/{}.{name}.html{anchor}",
        module.replace("::", "/"),
        kind.to_lowercase()
    )
}
fn online(page: &Page) -> Result<(), String> {
    let base = std::env::var("AMPER_DOCS_URL")
        .map_err(|_| "Set AMPER_DOCS_URL to your documentation site.".to_owned())?;
    if !base.starts_with("https://") && !base.starts_with("http://") {
        return Err("Use an HTTP or HTTPS documentation site.".into());
    }
    let target = target(page);
    let url = format!("{}/{target}", base.trim_end_matches('/'));
    let mut command = if cfg!(target_os = "windows") {
        let mut c = std::process::Command::new("rundll32.exe");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        std::process::Command::new(if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        })
    };
    let mut child = command.arg(url).spawn().map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        for _ in 0..100 {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.try_wait();
    });
    Ok(())
}

fn article(id: usize, columns: usize) -> Vec<String> {
    let page = &PAGES[id];
    let mut content = format!("{}   {}\n{}", page.kind, page.title, page.api);
    for part in [&page.signature, &page.body] {
        if !part.is_empty() {
            content.push_str("\n\n");
            content.push_str(part)
        }
    }
    let prefix = format!("{}::", page.path);
    let first = PAGES.partition_point(|p| p.path < prefix);
    for member in PAGES[first..]
        .iter()
        .take_while(|p| p.path.starts_with(&prefix))
    {
        if !member.path[prefix.len()..].contains("::") {
            content.push_str(&format!(
                "\n\n{}   {}   {}",
                member.kind,
                if matches!(member.kind.as_str(), "Method" | "Required method") {
                    ""
                } else {
                    &member.title
                },
                member.signature
            ));
            if !member.body.is_empty() {
                content.push('\n');
                content.push_str(&member.body)
            }
        }
    }
    wrap(&content, columns)
}

#[derive(Default)]
pub(super) struct Help {
    pub(super) visible: bool,
    pub(super) frame: DevOverlay,
    pub(super) scale: f32,
    query: String,
    hits: Vec<usize>,
    selected: usize,
    top: usize,
    scroll: usize,
    status: String,
    layout: Option<(usize, usize)>,
    lines: Vec<String>,
    history: Vec<(String, usize, usize)>,
    locate: bool,
}
impl Help {
    pub(super) fn pending(&mut self) {
        if let Some(query) = REQUEST.take() {
            self.open(&query);
        }
    }

    pub(super) fn open(&mut self, text: &str) {
        self.visible = true;
        self.query = text.into();
        self.refresh();
    }
    fn refresh(&mut self) {
        self.hits = search(&self.query);
        self.top = 0;
        self.select(0);
    }
    fn select(&mut self, n: usize) {
        self.selected = n.min(self.hits.len().saturating_sub(1));
        self.locate = true;
        self.scroll = 0;
        self.status.clear();
    }
    fn back(&mut self) {
        if let Some((query, index, scroll)) = self.history.pop() {
            self.open(&query);
            self.select(index);
            self.scroll = scroll;
            self.locate = false;
        }
    }
    fn follow(&mut self, row: usize) {
        let Some(&id) = self.hits.get(self.selected) else {
            return;
        };
        let Some(line) = self.lines.get(row) else {
            return;
        };
        let page = &PAGES[id];
        let name = if row == 1 {
            page.path
                .rsplit_once("::")
                .map(|(parent, _)| parent.to_string())
        } else {
            let mut parts = line.split_whitespace();
            match parts.next() {
                Some("Required" | "Method" | "Field" | "Variant" | "Constant" | "Type") => parts
                    .find(|s| !matches!(*s, "fn" | "unsafe" | "async" | "const" | "method"))
                    .map(|s| format!("{}::{}", page.path, s.split(['(', '<']).next().unwrap())),
                _ => None,
            }
        };
        if let Some(path) = name
            && PAGES.binary_search_by(|p| p.path.cmp(&path)).is_ok()
        {
            self.history
                .push((self.query.clone(), self.selected, self.scroll));
            self.open(&path);
        }
    }
    fn link(&mut self) {
        if let Some(&i) = self.hits.get(self.selected) {
            self.status = online(&PAGES[i]).err().unwrap_or_default()
        }
    }
    pub(super) fn key(&mut self, key: &KeyStroke) -> bool {
        if key.physical == PhysicalKey::Code(F1) {
            if key.pressed && !key.repeat {
                if self.visible {
                    self.visible = false
                } else {
                    self.visible = true;
                    if self.hits.is_empty() {
                        self.refresh()
                    }
                }
            }
            return true;
        }
        if !self.visible {
            return false;
        }
        if key.pressed {
            match key.physical {
                PhysicalKey::Code(Escape) => self.visible = false,
                PhysicalKey::Code(ArrowDown) => self.select(self.selected + 1),
                PhysicalKey::Code(ArrowUp) => self.select(self.selected.saturating_sub(1)),
                PhysicalKey::Code(PageDown) => self.scroll += 10,
                PhysicalKey::Code(PageUp) => self.scroll = self.scroll.saturating_sub(10),
                PhysicalKey::Code(Home) => self.scroll = 0,
                PhysicalKey::Code(End) => self.scroll = usize::MAX / 2,
                PhysicalKey::Code(ArrowLeft) => self.back(),
                PhysicalKey::Code(Backspace) => {
                    self.query.pop();
                    self.refresh()
                }
                PhysicalKey::Code(Delete) => self.open(""),
                PhysicalKey::Code(Enter) if !key.repeat => self.link(),
                _ => {
                    if let Some(t) = &key.text {
                        self.query.extend(t.chars().filter(|c| !c.is_control()));
                        self.refresh()
                    }
                }
            }
        }
        true
    }
    pub(super) fn present(&mut self, cx: &mut PresentCx<'_>, pointer: ActionId) {
        let pixels = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
        self.scale = cx.display_scale().min(pixels.x / 820.).min(pixels.y / 430.);
        let size = pixels / self.scale;
        let width = (size.x * 0.33).clamp(292., 440.);
        let rows = ((size.y - 150.) / 50.) as usize;
        let cursor = cx.input.cursor_pixels().map(|p| p / self.scale);
        let wheel = cx.input.wheel_pixels();
        if let Some(p) = cursor {
            if wheel != 0. {
                let delta = if wheel > 0. { -3 } else { 3 };
                if p.x < width {
                    self.select(self.selected.saturating_add_signed(delta))
                } else {
                    self.scroll = self.scroll.saturating_add_signed(delta)
                }
            }
            if cx.input.state().get(pointer).edges.pressed > 0 {
                if p.y < 60. && p.x > size.x - 135. {
                    self.visible = false
                } else if p.x < width && p.y >= 112. {
                    let row = self.top + ((p.y - 112.) / 50.) as usize;
                    if row < self.hits.len() && row < self.top + rows {
                        self.select(row)
                    }
                } else if p.x >= width && p.y > size.y - 58. {
                    self.link()
                } else if p.x >= width && p.y >= 88. {
                    self.follow(self.scroll + ((p.y - 88.) / 24.) as usize);
                }
            }
        }
        self.top = self
            .top
            .clamp((self.selected + 1).saturating_sub(rows), self.selected);
        let frame = &mut self.frame;
        *frame = DevOverlay::default();
        frame.panels.extend([
            Rect::new(Vec2::ZERO, Vec2::new(size.x, 64.)),
            Rect::new(Vec2::new(204., 10.), Vec2::new(size.x - 350., 44.)),
            Rect::new(Vec2::new(0., 64.), Vec2::new(width, size.y - 64.)),
            Rect::new(Vec2::new(width, 64.), size - Vec2::new(width, 64.)),
        ]);
        let cyan = [0.34, 0.84, 1., 1.];
        let muted = [0.64, 0.72, 0.82, 1.];
        let white = [0.94, 0.96, 1., 1.];
        let mut label = |x, y, s: String, c, max: f32| {
            frame.labels.push((
                Vec2::new(x, y),
                s.chars().take((max / 10.) as usize).collect(),
                c,
            ))
        };
        label(24., 22., "AMPER   /   HELP".into(), cyan, 190.);
        label(
            224.,
            22.,
            format!(
                "Search    {}|",
                self.query
                    .chars()
                    .skip(
                        self.query
                            .chars()
                            .count()
                            .saturating_sub(((size.x - 370.) / 10.) as usize - 12)
                    )
                    .collect::<String>()
            ),
            white,
            size.x - 370.,
        );
        label(size.x - 122., 22., "Esc  Close".into(), muted, 120.);
        label(
            24.,
            79.,
            format!("{} results", self.hits.len()),
            muted,
            width - 40.,
        );
        for (row, &id) in self.hits.iter().skip(self.top).take(rows).enumerate() {
            let page = &PAGES[id];
            let y = 114. + row as f32 * 50.;
            let active = self.selected == self.top + row;
            if active {
                frame.panels.push(Rect::new(
                    Vec2::new(8., y - 3.),
                    Vec2::new(width - 16., 47.),
                ));
                label(10., y + 10., ">".into(), cyan, 12.);
            }
            label(
                24.,
                y,
                page.title.clone(),
                if active { cyan } else { white },
                width - 42.,
            );
            let owner = page.path.rsplit("::").nth(1).unwrap_or_default();
            label(
                24.,
                y + 21.,
                format!("{}   {}", page.kind, owner),
                muted,
                width - 42.,
            );
        }
        label(
            24.,
            size.y - 32.,
            "Up/Down   Left back   Del clear".into(),
            muted,
            width - 30.,
        );
        let x = width + 30.;
        let available = size.x - x - 26.;
        let Some(&id) = self.hits.get(self.selected) else {
            label(
                x,
                100.,
                "No matches. Try a shorter name.".into(),
                white,
                available,
            );
            return;
        };
        let columns = (available / 10.) as usize;
        if self.layout != Some((id, columns)) {
            self.lines = article(id, columns);
            self.layout = Some((id, columns));
        }
        let lines = &self.lines;
        if self.locate {
            let q = self.query.trim().to_lowercase();
            if !q.is_empty()
                && !PAGES[id].qualified.contains(&q)
                && let Some(row) = lines.iter().position(|l| l.to_lowercase().contains(&q))
            {
                self.scroll = row.saturating_sub(2);
            }
            self.locate = false;
        }
        let capacity = ((size.y - 160.) / 24.) as usize;
        self.scroll = self.scroll.min(lines.len().saturating_sub(capacity));
        for (i, line) in lines.iter().enumerate().skip(self.scroll).take(capacity) {
            let color = if i == 0
                || ["Field ", "Method ", "Variant ", "# "]
                    .iter()
                    .any(|s| line.starts_with(s))
            {
                cyan
            } else if i == 1 {
                muted
            } else {
                white
            };
            label(
                x,
                88. + (i - self.scroll) as f32 * 24.,
                line.clone(),
                color,
                available,
            );
        }
        label(
            x,
            size.y - 44.,
            if self.status.is_empty() {
                format!(
                    "Open in online docs   Enter       {}/{}",
                    self.scroll + capacity.min(lines.len()),
                    lines.len()
                )
            } else {
                self.status.clone()
            },
            cyan,
            available,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coverage() {
        let baseline: BTreeSet<_> = include_str!("../../undocumented.txt").lines().collect();
        let missing: BTreeSet<_> = include_str!(concat!(env!("OUT_DIR"), "/missing.txt"))
            .lines()
            .collect();
        let total = PAGES.iter().filter(|p| p.kind != "Book").count();
        println!(
            "{} of {total} public declarations documented. Missing descriptions:\n{}",
            total - missing.len(),
            missing.iter().copied().collect::<Vec<_>>().join("\n")
        );
        let stale = baseline.difference(&missing).copied().collect::<Vec<_>>();
        assert!(
            stale.is_empty(),
            "Remove stale exemptions:\n{}",
            stale.join("\n")
        );
        let new = missing.difference(&baseline).copied().collect::<Vec<_>>();
        assert!(
            new.is_empty(),
            "Add /// documentation for:\n{}",
            new.join("\n")
        );
    }
    #[test]
    fn search_ranking() {
        let hits = search("TrAnSfOrM");
        assert_eq!(PAGES[hits[0]].path, "amper_edit::Transform");
        assert!(hits.iter().any(|&i| PAGES[i].kind == "Book"));
        assert_eq!(PAGES[search("amper_edit::Transform")[0]].title, "Transform");
        assert_eq!(PAGES[search("Using built-in help")[0]].kind, "Book");
    }
    #[test]
    fn script_navigation() {
        let mut help = Help::default();
        script_help("emit");
        help.pending();
        assert!(help.visible);
        assert_eq!(help.query, "Script::emit");
        assert_eq!(PAGES[help.hits[0]].signature, "emit(signal)");
    }
    #[test]
    fn reference_links() {
        let mut help = Help::default();
        help.open("Transform");
        help.lines = article(help.hits[0], 80);
        let row = help
            .lines
            .iter()
            .position(|l| l.starts_with("Field rotation"))
            .unwrap();
        help.follow(row);
        assert_eq!(
            target(&PAGES[help.hits[0]]),
            "doc/amper_edit/struct.Transform.html#structfield.rotation"
        );
        help.back();
        assert_eq!(help.query, "Transform");
        assert!(field_doc("Transform", "rotation").is_some());
        assert_eq!(
            PAGES[search("amper_client::render::Decal")[0]].title,
            "Decal"
        );
        assert_eq!(PAGES[search("ScreenId")[0]].kind, "Struct");
        let shake = &PAGES[search("amper_client::camera::Shake")[0]];
        assert_eq!(target(shake), "doc/amper_client/camera/struct.Shake.html");
        assert!(
            PAGES
                .iter()
                .any(|p| p.path == "amper_client_core::RigId::0")
        );
        for path in [
            "amper_client::camera::Shake",
            "amper_client::camera::Follow",
            "amper_assets::Model",
            "amper_client_core::RigId",
            "amper_core::ability::Footprint::query",
            "amper_client::editor::Editor::transforming",
        ] {
            let page = &PAGES[search(path)[0]];
            assert!(
                page.path == path || page.api == path,
                "{path} -> {}",
                page.path
            );
        }
    }
    #[test]
    fn navigation() {
        let mut help = Help::default();
        assert!(help.key(&KeyStroke::text(F1, "", true)));
        help.key(&KeyStroke::text(KeyT, "Transform", true));
        help.key(&KeyStroke::text(ArrowDown, "", true));
        assert_eq!(help.selected, 1);
        help.key(&KeyStroke::text(Escape, "", true));
        assert!(!help.visible);
        assert!(!help.key(&KeyStroke::text(KeyT, "t", true)));
    }
    #[test]
    fn wraps_long_unicode_tokens() {
        assert_eq!(wrap("a βγδε", 3), ["a", "βγδ", "ε"]);
    }
}
