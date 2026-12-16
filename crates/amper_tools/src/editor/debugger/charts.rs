use super::*;
use wire::Frame;
impl Debugger {
    pub(super) fn charts(&mut self, u: &mut Ui<'_, '_>) {
        let w = u.w;
        if self.tab != 2 {
            let label = if self.query.is_empty() {
                "Search…"
            } else {
                &self.query
            };
            if u.button(
                w - 200.,
                74.,
                190.,
                &fit(label, 175.),
                self.field == Some(Field::Search),
            ) {
                self.focus(Field::Search, self.query.clone())
            }
        }
        let query = self.query.to_lowercase();
        let matches = |s: &str| query.is_empty() || s.to_lowercase().contains(&query);
        if self.tab >= 4 {
            if u.button(10., 74., 108., "Snapshot", false)
                && self.live.as_ref().is_some_and(DebugSession::ready)
            {
                self.command(json!({"op":"diagnostics"}))
            }
            if self.live.as_ref().is_some_and(DebugSession::overdue) {
                u.label(130., 76., "Snapshot overdue. Check connection.", GOLD)
            } else if let Some(error) = &self.capture.rejection {
                u.label(130., 76., fit(error, w - 345.), RED)
            }
            if self.tab == 4
                && self.capture.diagnostics["script"] == true
                && self.capture.rejection.is_none()
                && w > 475.
                && self.live.as_ref().is_some_and(DebugSession::native_ready)
            {
                for (i, (title, op)) in [("Over", "step_over"), ("Out", "step_out")]
                    .iter()
                    .enumerate()
                {
                    if u.button(124. + i as f32 * 72., 74., 68., title, false) {
                        self.command(json!({"op":op}));
                    }
                }
            }
            let d = &self.capture.diagnostics;
            if self.tab == 5 {
                let m = &d["memory"];
                let Some(items) = m["largest_allocations"].as_array() else {
                    u.label(
                        16.,
                        116.,
                        "No allocation report. Take a snapshot on Vulkan or D3D12.",
                        DIM,
                    );
                    return;
                };
                u.label(
                    16.,
                    110.,
                    format!(
                        "Allocated {} B     Reserved {} B",
                        m["allocated_bytes"], m["reserved_bytes"]
                    ),
                    BLUE,
                );
                let rows = items
                    .iter()
                    .filter(|a| matches(a["name"].as_str().unwrap_or_default()))
                    .collect::<Vec<_>>();
                u.scroll(&mut self.offset, rows.len(), 9);
                for (i, a) in rows.iter().skip(self.offset).take(9).enumerate() {
                    let y = 142. + 24. * i as f32;
                    u.label(
                        16.,
                        y,
                        fit(a["name"].as_str().unwrap_or("Unnamed"), w - 200.),
                        TEXT,
                    );
                    u.label(w - 170., y, format!("{} B", a["size"]), GREEN)
                }
            } else {
                let Some(stack) = d["stack"].as_array().filter(|a| !a.is_empty()) else {
                    u.label(
                        16.,
                        116.,
                        "No script stack. Pause and take a snapshot with Game::debug_stack.",
                        DIM,
                    );
                    return;
                };
                let split = w * 0.48;
                u.label(16., 108., "Stack frames", BLUE);
                u.label(split, 108., "Local variables", GREEN);
                self.stack_index = self.stack_index.min(stack.len() - 1);
                if u.hit(0., 108., split, 265.) {
                    u.scroll(&mut self.offset, stack.len(), 9)
                }
                for (i, f) in stack.iter().enumerate().skip(self.offset).take(9) {
                    let label = format!(
                        "{}   {}",
                        f["name"].as_str().unwrap_or("?"),
                        f["source"].as_str().unwrap_or("")
                    );
                    if u.button(
                        12.,
                        138. + 25. * (i - self.offset) as f32,
                        split - 20.,
                        &fit(&label, split - 32.),
                        self.stack_index == i,
                    ) {
                        self.stack_index = i;
                        self.prop_pass = 0
                    }
                }
                if let Some(vars) = stack[self.stack_index]["locals"].as_object() {
                    let vars = vars.iter().filter(|(k, _)| matches(k)).collect::<Vec<_>>();
                    if u.hit(split, 108., w - split, 265.) {
                        u.scroll(&mut self.prop_pass, vars.len(), 9)
                    }
                    for (i, (k, v)) in vars.iter().skip(self.prop_pass).take(9).enumerate() {
                        u.label(
                            split,
                            140. + 25. * i as f32,
                            fit(&format!("{k}    {v}"), w - split - 16.),
                            TEXT,
                        )
                    }
                }
            }
            return;
        }
        if self.tab == 3 {
            if let Some(detail) = &self.error_detail {
                if u.button(10., 74., 100., "< Back", false) {
                    self.error_detail = None;
                    self.prop_pass = 0;
                    return;
                }
                let width = ((w - 36.) / 9.).max(1.) as usize;
                let lines = detail
                    .lines()
                    .flat_map(|line| {
                        line.chars()
                            .collect::<Vec<_>>()
                            .chunks(width)
                            .map(|chunk| chunk.iter().collect::<String>())
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>();
                if u.hit(0., 100., w, 270.) {
                    u.scroll(&mut self.prop_pass, lines.len(), 11)
                }
                for (i, line) in lines.iter().skip(self.prop_pass).take(11).enumerate() {
                    u.label(
                        15.,
                        108. + 24. * i as f32,
                        line,
                        if line.starts_with('>') { GOLD } else { TEXT },
                    )
                }
                return;
            }
            if u.button(10., 74., 130., "Errors only", self.errors_only) {
                self.errors_only = !self.errors_only;
                self.offset = 0
            }
            let lines = self
                .capture
                .logs
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, (err, s))| (!self.errors_only || *err) && matches(s))
                .collect::<Vec<_>>();
            u.scroll(&mut self.offset, lines.len(), 11);
            for (i, (original, (err, s))) in lines.iter().skip(self.offset).take(11).enumerate() {
                if u.cx.pressed && u.hit(12., 108. + 24. * i as f32, w - 24., 24.) {
                    let mut detail = s.clone();
                    if let Some(src) = source_context(&self.dir, s) {
                        detail.push_str(&src)
                    }
                    append_trace(&mut detail, &self.capture.logs, *original);
                    self.error_detail = Some(detail);
                    self.prop_pass = 0
                }
                u.label(
                    15.,
                    108. + 24. * i as f32,
                    fit(s, w - 32.),
                    if *err { RED } else { TEXT },
                )
            }
            if lines.is_empty() {
                u.label(15., 112., "No matching messages", DIM)
            }
            return;
        }
        let frames = &self.capture.frames;
        if frames.is_empty() {
            u.label(
                16.,
                120.,
                "Run a game or open a profile recording to see frames.",
                DIM,
            );
            return;
        }
        let width = w - 32.;
        let n = frames.len();
        let found = self
            .selected
            .and_then(|id| frames.binary_search_by_key(&id, |f| f.frame).ok());
        let index = found.unwrap_or(n - 1);
        let old_zoom = self.zoom;
        if u.button(10., 74., 74., "Latest", self.selected.is_none()) {
            self.anchor = None;
            self.zoom = 0;
            self.selected = None
        }
        for (i, name) in ["<", ">"].iter().enumerate() {
            if u.button(90. + 32. * i as f32, 74., 30., name, false) {
                self.selected = Some(
                    frames[if i == 0 {
                        index.saturating_sub(1)
                    } else {
                        (index + 1).min(n - 1)
                    }]
                    .frame,
                );
            }
        }
        let chart_hover = self.tab != 2 && u.hit(16., 104., width, 68.);
        let wheel = if chart_hover { u.cx.wheel } else { 0. };
        if self.tab != 2 {
            if u.button(155., 74., 28., "−", false) || wheel < 0. {
                self.zoom = self.zoom.saturating_sub(1)
            }
            if u.button(185., 74., 28., "+", false) || wheel > 0. {
                self.zoom = (self.zoom + 1).min(n.ilog2().saturating_sub(1))
            }
        }
        let count = (n >> self.zoom).max(2).min(n);
        let at = |id| {
            frames
                .binary_search_by_key(&id, |f| f.frame)
                .unwrap_or_else(|i| i.min(n - 1))
        };
        let mut first = self.anchor.map(at).unwrap_or(n - count).min(n - count);
        if self.zoom == 0 {
            self.anchor = None;
        } else if self.zoom != old_zoom {
            let old_count = (n >> old_zoom).max(2).min(n);
            let old_first = self
                .anchor
                .map(at)
                .unwrap_or(n - old_count)
                .min(n - old_count);
            first = if wheel != 0. {
                let fraction = ((u.cx.cursor.unwrap().x - u.origin.x - 16.) / width).clamp(0., 1.);
                old_first.saturating_add_signed(
                    ((old_count as f32 - count as f32) * fraction).round() as isize,
                )
            } else {
                index.saturating_sub(count / 2)
            }
            .min(n - count);
            self.anchor = Some(frames[first].frame);
        } else if self.selected != found.map(|i| frames[i].frame)
            && let Some(id) = self.selected
        {
            let i = at(id);
            first = first.clamp((i + 1).saturating_sub(count), i.min(n - count));
            self.anchor = Some(frames[first].frame);
        }
        if self.tab != 2 {
            for (j, label) in ["«", "»"].iter().enumerate() {
                if u.button(215. + j as f32 * 28., 74., 28., label, false) && self.zoom > 0 {
                    first = if j == 0 {
                        first.saturating_sub(count / 2)
                    } else {
                        (first + count / 2).min(n - count)
                    };
                    self.anchor = Some(frames[first].frame);
                }
            }
        }
        if self.zoom > 0 && self.tab != 2 {
            let y = 168.;
            u.line((16., y), (w - 16., y), 4., GRID);
            let scale = width / n as f32;
            if u.cx.pressed && u.hit(16., 162., width, 12.) {
                self.pan = Some((u.cx.cursor.unwrap().x, first))
            }
            if !(u.cx.held || u.cx.pressed) {
                self.pan = None
            }
            if let Some((start, base)) = self.pan
                && let Some(pos) = u.cx.cursor
            {
                first = base
                    .saturating_add_signed(((pos.x - start) / scale).round() as isize)
                    .min(n - count);
                self.anchor = Some(frames[first].frame);
            }
            u.line(
                (16. + first as f32 * scale, y),
                (16. + (first + count) as f32 * scale, y),
                5.,
                BLUE,
            )
        } else {
            self.pan = None
        }
        let end = first + count;
        let visible = || frames.iter().enumerate().skip(first).take(count);
        let x = |i: usize| 16. + width * (i - first) as f32 / (count - 1).max(1) as f32;
        let render_time = |frame: &Frame, source: &str| {
            frame
                .passes
                .iter()
                .filter(|p| p.source == source && matches(&p.name))
                .map(|p| p.ms as f32)
                .reduce(|a, b| a + b)
        };
        let gpu_time = |f: &Frame| render_time(f, "gpu");
        let cpu_time = |f: &Frame| render_time(f, "cpu");
        let metrics = [
            ("live_bytes", "Heap B"),
            ("draws", "Draws"),
            ("entities", "Entities"),
            ("sent", "Sent B"),
            ("received", "Recv B"),
        ];
        let monitor = (0..5).find(|&i| {
            self.tab == 2 && self.enabled[i] && u.hit(16., 132. + 52. * i as f32, width, 24.)
        });
        let gpu = self.tab == 1 && u.hit(16., 138., width, 22.);
        if self.pan.is_none()
            && (u.cx.pressed || u.cx.held)
            && (if self.tab == 2 {
                monitor.is_some()
            } else {
                gpu || u.hit(16., 109., width, if self.tab == 1 { 25. } else { 51. })
            })
        {
            let mouse = u.cx.cursor.unwrap().x - u.origin.x;
            let values = visible().filter_map(|(i, f)| {
                let v = if let Some(m) = monitor {
                    f.monitors[metrics[m].0].as_u64().map(|n| n as f32)
                } else if gpu {
                    gpu_time(f)
                } else if self.tab == 1 {
                    cpu_time(f)
                } else {
                    Some(f.ns as f32)
                };
                v.map(|v| (i, x(i), v))
            });
            if let Some(i) = pick_peak(mouse, values) {
                self.selected = Some(frames[i].frame);
                self.offset = 0;
                self.prop_pass = 0;
            }
        }
        if let Some(id) = self.selected
            && frames.binary_search_by_key(&id, |f| f.frame).is_err()
        {
            u.label(
                274.,
                76.,
                format!("Frame #{id} expired. Choose Latest."),
                GOLD,
            );
            return;
        }
        let index = self
            .selected
            .and_then(|id| frames.binary_search_by_key(&id, |f| f.frame).ok())
            .unwrap_or(n - 1);
        let f = &frames[index];
        u.label(
            274.,
            76.,
            fit(
                &format!(
                    "#{}  {:.2} ms  Δ {:.2} ms",
                    f.frame,
                    f.ns as f64 / 1e6,
                    f.interval_ns as f64 / 1e6
                ),
                w - 480.,
            ),
            TEXT,
        );
        let plot = |u: &mut Ui<'_, '_>,
                    y: f32,
                    h: f32,
                    color: Color,
                    value: &dyn Fn(&Frame) -> Option<f32>| {
            let peak = visible().filter_map(|(_, f)| value(f)).fold(1f32, f32::max);
            let mut last = None;
            let mut column = -1.;
            let mut top = f32::MAX;
            u.line((16., y), (w - 16., y), 1., GRID);
            for (i, frame) in visible() {
                let px = x(i).floor();
                if frame.gap.is_some() {
                    u.line(
                        (px, y - h),
                        (px, y),
                        6.,
                        if frame.gap == Some("Recording stopped") {
                            DIM
                        } else {
                            RED
                        },
                    );
                    last = None;
                    column = -1.;
                }
                if let Some(v) = value(frame) {
                    let py = y - v / peak * h;
                    if column != px {
                        if column >= 0. {
                            let pt = (column, top);
                            if let Some(prev) = last {
                                u.line(prev, pt, 1.6, color)
                            }
                            last = Some(pt);
                        }
                        column = px;
                        top = py;
                    } else {
                        top = top.min(py)
                    }
                } else {
                    last = None;
                    column = -1.;
                }
                if (i + 1 == end || frames[i + 1].gap.is_some() || value(&frames[i + 1]).is_none())
                    && column >= 0.
                {
                    u.line(
                        last.unwrap_or((column - 1., top)),
                        (column, top),
                        1.6,
                        color,
                    )
                }
            }
            if (first..end).contains(&index) {
                u.line((x(index), y - h), (x(index), y), 2., GOLD);
            }
        };
        if self.tab == 2 {
            if let Some(gap) = f.gap {
                u.label(w - 195., 76., gap, GOLD)
            }
            for (i, (key, label)) in metrics.iter().enumerate() {
                let y = 106. + 52. * i as f32;
                let s = f.monitors[key]
                    .as_u64()
                    .map_or("n/a".into(), |v| v.to_string());
                if u.button(10., y, 214., &format!("{label}   {s}"), self.enabled[i]) {
                    self.enabled[i] = !self.enabled[i]
                }
                if self.enabled[i] {
                    plot(u, y + 47., 19., [GREEN, BLUE, GOLD, BLUE, GREEN][i], &|f| {
                        f.monitors[key].as_u64().map(|n| n as f32)
                    })
                }
            }
            return;
        }
        if self.tab == 1 {
            plot(u, 133., 24., BLUE, &cpu_time);
            plot(u, 159., 21., GREEN, &gpu_time);
        } else {
            plot(u, 159., 50., BLUE, &|f| Some(f.ns as f32));
        }
        if let Some(gap) = f.gap {
            u.label(20., 106., gap, GOLD)
        }
        let split = if self.tab == 1 { w - 12. } else { w * 0.54 };
        if self.tab == 0 {
            let cols = [14., split - 217., split - 165., split - 84.];
            for (k, label) in ["Scope", "Calls", "Self ms", "Total ms"].iter().enumerate() {
                if u.button(
                    cols[k],
                    177.,
                    if k == 1 { 50. } else { 76. },
                    label,
                    self.sort == k,
                ) {
                    self.reverse = self.sort == k && !self.reverse;
                    self.sort = k;
                    self.offset = 0;
                }
            }
            if f.dropped > 0 {
                u.label(22., 144., format!("{} dropped", f.dropped), GOLD)
            }
            let mut rows = aggregate(&f.scopes);
            rows.retain(|r| matches(r.name));
            rows.sort_by(|a, b| match self.sort {
                0 => a.name.cmp(b.name),
                1 => b.calls.cmp(&a.calls),
                2 => b.own.cmp(&a.own),
                _ => b.total.cmp(&a.total),
            });
            if self.reverse {
                rows.reverse()
            }
            if u.hit(0., 175., split, 195.) {
                u.scroll(&mut self.offset, rows.len(), 7)
            }
            for (i, r) in rows.iter().skip(self.offset).take(7).enumerate() {
                let y = 206. + 23. * i as f32;
                u.label(cols[0], y, fit(r.name, cols[1] - 18.), TEXT);
                u.label(cols[1], y, r.calls, DIM);
                for (k, t) in [r.own, r.total].iter().enumerate() {
                    u.label(
                        cols[k + 2],
                        y,
                        format!("{:.3}", *t as f64 / 1e6),
                        if k == 0 { BLUE } else { TEXT },
                    )
                }
            }
        }
        let start = if self.tab == 1 { 14. } else { split + 8. };
        let passes = f
            .passes
            .iter()
            .filter(|p| matches(&p.name))
            .collect::<Vec<_>>();
        if self.tab == 1 {
            let gpu = gpu_time(f).map_or("pending or unavailable".into(), |v| format!("{v:.3} ms"));
            u.label(
                start,
                180.,
                cpu_time(f).map_or("CPU encoding unavailable".into(), |ms| {
                    format!("CPU encoding   {ms:.3} ms")
                }),
                BLUE,
            );
            u.label(
                start + 260.,
                180.,
                format!("GPU history   ·   {gpu}"),
                GREEN,
            );
        } else {
            u.label(start, 180., "Pass timings", GREEN)
        }
        if passes.is_empty() {
            u.label(start, 210., "No matching samples", DIM)
        }
        if u.hit(start, 175., w - start, 195.) {
            u.scroll(&mut self.prop_pass, passes.len(), 7)
        }
        for (i, p) in passes.iter().skip(self.prop_pass).take(7).enumerate() {
            let y = 206. + 23. * i as f32;
            let gpu = p.source == "gpu";
            let color = if gpu { GREEN } else { GOLD };
            u.label(start, y, if gpu { "GPU" } else { "CPU" }, color);
            u.label(
                start + 46.,
                y,
                fit(
                    &p.name,
                    if self.tab == 1 {
                        170.
                    } else {
                        w - start - 156.
                    },
                ),
                TEXT,
            );
            if self.tab == 1 {
                let peak = f
                    .passes
                    .iter()
                    .filter(|other| other.source == p.source)
                    .map(|p| p.ms)
                    .fold(0.001, f64::max);
                u.line(
                    (234., y + 10.),
                    (234. + (w - 346.) * (p.ms / peak) as f32, y + 10.),
                    9.,
                    color,
                )
            }
            u.label(w - 104., y, format!("{:.3} ms", p.ms), TEXT);
        }
    }
}

// A dense trace shows one maximum per logical pixel. Use the same bucket and
// series for seeking, then let the arrow buttons visit adjacent samples.
fn pick_peak(mouse: f32, samples: impl Iterator<Item = (usize, f32, f32)>) -> Option<usize> {
    samples
        .min_by(|a, b| {
            let distance = |x: f32| (mouse.floor() - x.floor()).abs();
            distance(a.1)
                .total_cmp(&distance(b.1))
                .then_with(|| b.2.total_cmp(&a.2))
        })
        .map(|sample| sample.0)
}

#[test]
fn seeking_finds_peak_in_dense_pixel() {
    let samples = [(0, 15.9, 10.), (1, 16., 1.), (2, 16.8, 8.), (3, 17., 9.)];
    assert_eq!(pick_peak(16.1, samples.into_iter()), Some(2));
}

#[derive(Default)]
struct Timing<'a> {
    name: &'a str,
    calls: usize,
    own: u128,
    total: u128,
}
fn aggregate(scopes: &[wire::Span]) -> Vec<Timing<'_>> {
    let mut ordered = scopes.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|s| (s.thread, s.start_ns, s.depth));
    let mut stack: Vec<&wire::Span> = vec![];
    let mut rows = std::collections::BTreeMap::<&str, Timing>::new();
    for s in ordered {
        let end = s.start_ns.saturating_add(s.ns);
        while stack.last().is_some_and(|p| {
            p.thread != s.thread || p.depth >= s.depth || p.start_ns.saturating_add(p.ns) < end
        }) {
            stack.pop();
        }
        if let Some(parent) = stack.last() {
            let row = rows.get_mut(parent.name.as_str()).unwrap();
            row.own = row.own.saturating_sub(s.ns as u128);
        }
        let row = rows.entry(&s.name).or_default();
        row.name = &s.name;
        row.calls += 1;
        row.total += s.ns as u128;
        row.own += s.ns as u128;
        stack.push(s);
    }
    rows.into_values().collect()
}
#[test]
fn nested_scopes_across_threads() {
    let span = |name: &str, thread, depth, start_ns, ns| wire::Span {
        name: name.into(),
        thread,
        depth,
        start_ns,
        ns,
    };
    let spans = [
        span("leaf", 1, 2, 3, 2),
        span("child", 1, 1, 2, 5),
        span("root", 1, 0, 0, 10),
        span("root", 2, 0, 1, 8),
    ];
    let rows = aggregate(&spans);
    assert_eq!((rows[2].calls, rows[2].own, rows[2].total), (2, 13, 18));
    assert_eq!(rows[0].own, 3);
}

// Display source as plain text. Never execute paths supplied by a game.
fn source_context(root: &Path, message: &str) -> Option<String> {
    let root = root.canonicalize().ok()?;
    for token in message.split_whitespace() {
        let Some((file, line)) = token.trim_end_matches(':').rsplit_once(':') else {
            continue;
        };
        let Ok(line) = line.parse::<usize>() else {
            continue;
        };
        let (file, line) = file
            .rsplit_once(':')
            .and_then(|(path, l)| Some((path, l.parse::<usize>().ok()?)))
            .unwrap_or((file, line));
        let Ok(path) = root.join(file).canonicalize() else {
            continue;
        };
        if !path.starts_with(&root) || !path.is_file() || path.metadata().ok()?.len() > 1024 * 1024
        {
            continue;
        }
        let text = std::fs::read_to_string(path).ok()?;
        let mut result = format!("\n{file}\n");
        for (i, s) in text
            .lines()
            .enumerate()
            .skip(line.saturating_sub(5))
            .take(10)
        {
            result.push_str(&format!(
                "{} {}  {s}\n",
                if i + 1 == line { ">" } else { " " },
                i + 1
            ))
        }
        return Some(result);
    }
    None
}

fn append_trace(
    detail: &mut String,
    logs: &std::collections::VecDeque<(bool, String)>,
    original: usize,
) {
    for (_, line) in logs.iter().skip(original + 1).take(32) {
        if !line.starts_with(char::is_whitespace) {
            break;
        }
        detail.push('\n');
        detail.push_str(line);
    }
}
#[test]
fn trace_uses_original_index_and_keeps_filtered_context() {
    let logs = ["older", "failed", "  at foo", "next", "  at bar"]
        .map(|s| (true, s.to_owned()))
        .into();
    let mut detail = "failed".to_owned();
    append_trace(&mut detail, &logs, 1);
    assert_eq!(detail, "failed\n  at foo");
}
