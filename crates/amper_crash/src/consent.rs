//! Show one modal per pending report. Closing it leaves the report local.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
/// Player decision covering one local crash report.
pub enum Choice {
    /// Authorize queueing this report for delivery to the displayed destination.
    Send,
    /// Remove this report and its companion trace.
    Delete,
    /// Keep the report local for review in a later session.
    Later,
}

/// Shows consent for one report, yielding `None` while undecided and [`Choice::Later`] on
/// dismissal. Sending requires an endpoint and at most 32 MiB.
pub fn dialog(ctx: &egui::Context, endpoint: &str, report: &str, bytes: u64) -> Option<Choice> {
    let modal = egui::Modal::new("amper_crash_consent".into()).show(ctx, |ui| {
        ui.set_width(380.);
        ui.heading("Help diagnose the crash?");
        ui.label("The game encountered an error. Sending this report is optional.");
        ui.add_space(8.);
        ui.strong(format!("{report} · {bytes} bytes"));
        ui.label("Reports may include file paths, error text and stack traces.");
        ui.label("Memory dumps can also contain personal information and secrets.");
        let allowed = bytes <= 32 * 1024 * 1024 && !endpoint.is_empty();
        if allowed {
            ui.label("Send once to");
            ui.monospace(endpoint);
            ui.label("If offline, we’ll retry later. This won’t enable analytics.");
        } else {
            ui.label("Local only. Uploads require a destination and a report under 32 MiB.");
        }
        ui.add_space(12.);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Delete report").clicked() {
                Some(Choice::Delete)
            } else if ui.button("Ask later").clicked() {
                Some(Choice::Later)
            } else if allowed && ui.button("Send report").clicked() {
                Some(Choice::Send)
            } else {
                None
            }
        })
        .inner
    });
    modal
        .inner
        .or_else(|| modal.should_close().then_some(Choice::Later))
}

#[cfg(not(target_arch = "wasm32"))]
/// Per-session list of pending reports, reviewed one at a time against a chosen destination.
pub struct Review {
    reports: Vec<(std::path::PathBuf, u64, Option<String>)>,
    destination: Option<crate::Destination>,
}
#[cfg(not(target_arch = "wasm32"))]
impl Review {
    /// Snapshot pending reports once. A later decision lasts for this session.
    pub fn new(
        inbox: &crate::Inbox,
        destination: Option<crate::Destination>,
    ) -> std::io::Result<Self> {
        let mut reports = Vec::new();
        for path in inbox.pending()? {
            let look = || -> std::io::Result<_> {
                let size = path.metadata()?.len();
                let digest = if size <= crate::LIMIT {
                    Some(crate::queue::fingerprint(&std::fs::read(&path)?))
                } else {
                    None
                };
                Ok((size, digest))
            };
            match look() {
                Ok((size, digest)) => reports.push((path, size, digest)),
                // Another copy of the game decided it since the list was made.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            reports,
            destination,
        })
    }
    /// Call each frame. Returns true once all reports have been reviewed.
    pub fn show(&mut self, ctx: &egui::Context, inbox: &crate::Inbox) -> std::io::Result<bool> {
        if let Some((path, size, digest)) = self.reports.last() {
            let dest = self.destination.as_ref();
            let kind = if path.extension().is_some_and(|s| s == "dmp") {
                "Memory dump"
            } else {
                "Panic trace"
            };
            if let Some(choice) = dialog(ctx, dest.map_or("", crate::Destination::url), kind, *size)
            {
                // Another review, as in a second copy of the game, may have decided it already.
                let decided = inbox.reviewed(path, choice, dest, digest.as_deref());
                let gone = matches!(path.try_exists(), Ok(false));
                if decided.is_ok() || gone {
                    self.reports.pop();
                    return Ok(self.reports.is_empty());
                }
                decided?;
            }
        }
        Ok(self.reports.is_empty())
    }
}
