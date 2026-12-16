use super::*;

pub(super) fn usage(scene: &dyn SceneAdapter, path: &str) -> String {
    let normalize = |s: &str| {
        s.replace('\\', "/")
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect::<Vec<_>>()
            .join("/")
    };
    let target = normalize(path);
    let count = scene
        .ids()
        .iter()
        .filter_map(|id| scene.inspect(id))
        .map(|e| {
            e.components
                .values()
                .flat_map(|c| c.values())
                .filter(|f| matches!(&f.value,Value::Asset{path:p,..} if normalize(p)==target))
                .count()
        })
        .sum::<usize>();
    if count > 1 {
        format!("Shared by {count} fields")
    } else {
        "Single use".into()
    }
}
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

// Uncommitted copies belong to the job, including after cancellation or a stale selection.
#[derive(Default)]
struct Copies(Vec<std::path::PathBuf>);
impl Drop for Copies {
    fn drop(&mut self) {
        for path in self.0.drain(..) {
            let _ = std::fs::remove_file(path);
        }
    }
}
pub(super) struct CopyJob {
    original: Document,
    cancel: Arc<AtomicBool>,
    receiver: mpsc::Receiver<io::Result<(Document, Copies)>>,
}
impl Drop for CopyJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
fn copy_assets(
    project: std::path::PathBuf,
    mut doc: Document,
    c: &str,
    k: &str,
    cancel: &AtomicBool,
) -> io::Result<(Document, Copies)> {
    use std::{
        fs,
        io::{Read, Write},
    };
    let project = project.canonicalize()?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut created = Copies::default();
    let mut buffer = vec![0; 256 * 1024];
    for e in doc.values_mut() {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("Copy canceled"));
        }
        let Value::Asset { path, .. } = &mut field_mut(e, c, k)?.value else {
            return Err(stale());
        };
        let src = project.join(&*path).canonicalize()?;
        if !src.starts_with(&project) || !src.is_file() {
            return Err(io::Error::other("Expected a project file"));
        }
        // Keep the complete suffix so the browser still recognizes .prefab.json and friends.
        let (stem, ext) = src
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.split_once('.'))
            .ok_or_else(stale)?;
        let mut file = fs::File::open(&src)?;
        let (dst, mut out) = (1..=999)
            .find_map(|i| {
                let dst = src.with_file_name(format!("{stem}-local-{i}.{ext}"));
                match fs::File::create_new(&dst) {
                    Ok(out) => Some(Ok((dst, out))),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => None,
                    Err(err) => Some(Err(err)),
                }
            })
            .ok_or_else(|| io::Error::other("No available local filename"))??;
        *path = dst
            .strip_prefix(&project)
            .map_err(io::Error::other)?
            .to_string_lossy()
            .replace('\\', "/");
        created.0.push(dst);
        let size = file.metadata()?.len();
        for index in 0..size.div_ceil(buffer.len() as u64) {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::other("Copy canceled"));
            }
            if Instant::now() > deadline {
                return Err(io::Error::other("Asset copy timed out"));
            }
            let remaining = size - index * buffer.len() as u64;
            let chunk = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..chunk])?;
            out.write_all(&buffer[..chunk])?;
        }
        out.flush()?;
        if file.metadata()?.len() != size {
            return Err(io::Error::other("Asset changed during copy"));
        }
    }
    Ok((doc, created))
}
impl Editor {
    pub(super) fn local_asset(
        &mut self,
        s: &mut dyn SceneAdapter,
        c: &str,
        k: &str,
    ) -> io::Result<()> {
        if self.inspector.copy_job.is_some() {
            return Err(io::Error::other("Copy in progress"));
        }
        let root = self
            .inspector
            .workspace
            .as_deref()
            .and_then(|p| p.parent()?.parent())
            .ok_or_else(stale)?
            .to_owned();
        let original = self.snapshots(s)?;
        let doc = original.clone();
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let (c, k) = (c.to_owned(), k.to_owned());
        std::thread::Builder::new()
            .name("Local asset copy".into())
            .spawn(move || {
                let _ = sender.send(copy_assets(root, doc, &c, &k, &stop));
            })?;
        self.inspector.copy_job = Some(CopyJob {
            original,
            receiver,
            cancel,
        });
        self.status = "Copying assets   Esc to cancel".into();
        Ok(())
    }
    pub(in crate::editor) fn poll_asset_copy(
        &mut self,
        s: &mut dyn SceneAdapter,
    ) -> io::Result<()> {
        let Some(job) = self.inspector.copy_job.as_ref() else {
            return Ok(());
        };
        let result = match job.receiver.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(io::Error::other("Asset copy interrupted"))
            }
            Ok(result) => result,
        };
        let job = self.inspector.copy_job.take().ok_or_else(stale)?;
        let (doc, mut created) = result?;
        if self.snapshots(s)? != job.original {
            return Err(stale());
        }
        self.apply_selection(s, doc)?;
        created.0.clear();
        self.status = "Local copies ready".into();
        Ok(())
    }
}

#[test]
fn copy_does_not_overwrite_and_undo_relinks() {
    #[derive(Edit)]
    struct Image {
        #[edit(asset("json"))]
        image: String,
    }
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("local-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.prefab.json"), b"shared").unwrap();
    std::fs::write(root.join("a-local-1.prefab.json"), b"other").unwrap();
    let mut scene = JsonScene::new(root.join("scene.json"), Document::new());
    let mut editor = Editor::default();
    editor.inspector.workspace(&root);
    let mut entity = Entity::default();
    entity.components.insert(
        "Image".into(),
        Image {
            image: "a.prefab.json".into(),
        }
        .fields(),
    );
    editor
        .insert_all(&mut scene, [entity.clone(), entity])
        .unwrap();
    assert_eq!(usage(&scene, "a.prefab.json"), "Shared by 2 fields");
    let before = scene.entities.clone();
    editor.local_asset(&mut scene, "Image", "image").unwrap();
    for _ in 0..500 {
        editor.poll_asset_copy(&mut scene).unwrap();
        if editor.inspector.copy_job.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        editor.inspector.copy_job.is_none(),
        "copy timed out after five seconds"
    );
    assert_eq!(
        std::fs::read(root.join("a-local-1.prefab.json")).unwrap(),
        b"other"
    );
    assert_eq!(
        std::fs::read(root.join("a-local-2.prefab.json")).unwrap(),
        b"shared"
    );
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities, before);
    std::fs::remove_dir_all(root).unwrap();
}

impl InspectorState {
    pub(super) fn asset_usage(&mut self, s: &dyn SceneAdapter, path: &str) -> String {
        let rev = s.asset_revision();
        if let Some((version, stored, label)) = &self.usage_cache
            && *version == rev
            && stored == path
        {
            return label.clone();
        }
        let label = usage(s, path);
        self.usage_cache = Some((rev, path.into(), label.clone()));
        label
    }
}
