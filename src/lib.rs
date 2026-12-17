//! Local handoff to RAWmakase's photo-source extension. Every source scope
//! gets a fresh inbox. Requests never follow the user into a different catalog.
use anyhow::{Context, Result, ensure};
use rawmakase_extension::{
    ErrorCode, Extension, Host, RemoteError, Source,
    protocol::method::{Reported, SourceReport, SourceStarted},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, TryLockError},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn root() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", "RAWmakase Scanner")
        .context("Missing scanner data directory")?;
    Ok(dirs.data_local_dir().join("sources"))
}

fn live(dir: &Path) -> bool {
    File::open(dir.join("active"))
        .is_ok_and(|f| matches!(f.try_lock_shared(), Err(TryLockError::WouldBlock)))
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Negative {
    Color,
    Bw,
}

// Omitting the optional field keeps a plain import compatible with v0.2.
#[derive(Serialize, Deserialize)]
struct Import(
    PathBuf,
    bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] Option<Negative>,
);

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Receipt {
    Added(i64),
    Negative { photo: i64, converting: Option<u32> },
}

#[derive(Debug)]
pub struct Library {
    dir: PathBuf,
    pub catalog: String,
}

impl Library {
    pub fn connected() -> Result<Self> {
        Self::find(&root()?)
    }
    fn find(base: &Path) -> Result<Self> {
        let mut found = None;
        if base.is_dir() {
            for entry in fs::read_dir(base)? {
                let dir = entry?.path();
                if live(&dir) {
                    ensure!(
                        found.is_none(),
                        "Multiple RAWmakase catalogs are connected. Leave one scanner source enabled."
                    );
                    found = Some(Self {
                        catalog: fs::read_to_string(dir.join("catalog"))?,
                        dir,
                    });
                }
            }
        }
        found.context(
            "Open RAWmakase and enable RAWmakase Scanner under Extensions > Photo sources.",
        )
    }

    /// Returns only after the editor confirms the photo's catalog ID.
    pub fn add(&self, path: &Path, show: bool, negative: Option<Negative>) -> Result<Receipt> {
        ensure!(
            live(&self.dir),
            "The RAWmakase catalog changed. Try Add to library again."
        );
        let request = tempfile::Builder::new()
            .prefix("import-")
            .tempdir_in(&self.dir)?;
        let dir = request.path();
        let data = serde_json::to_vec(&Import(std::path::absolute(path)?, show, negative))?;
        publish(dir, "request", &data)?;
        let start = Instant::now();
        loop {
            let response = dir.join("answer");
            if response.exists() {
                let reply: Result<Receipt, String> = serde_json::from_slice(&fs::read(response)?)?;
                return reply.map_err(anyhow::Error::msg);
            }
            ensure!(
                live(&self.dir) && start.elapsed() < Duration::from_secs(130),
                "No import confirmation. Check the library before retrying."
            );
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn publish(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(data)?;
    temp.persist_noclobber(dir.join(name))?;
    Ok(())
}

struct ScannerSource {
    base: PathBuf,
    running: Option<Arc<AtomicBool>>,
}
impl Drop for ScannerSource {
    fn drop(&mut self) {
        self.stop(0);
    }
}
impl Source for ScannerSource {
    fn start(&mut self, host: Host, started: SourceStarted) -> Result<(), RemoteError> {
        self.listen(started, move |request, film| {
            let Some(film) = film else {
                return Ok((host.report(request)?, None));
            };
            // The pinned SDK predates optional conversion. Older editors
            // ignore the extra field and omit the conversion count.
            let params = negative_params(request, film)?;
            let until = Instant::now() + Duration::from_secs(60);
            loop {
                match host.request("source.report", params.clone()) {
                    Err(e) if e.code == ErrorCode::Busy && Instant::now() < until => {
                        thread::sleep(Duration::from_millis(250));
                    }
                    reply => {
                        let value = reply?;
                        let converting = serde_json::from_value(value["converting"].clone())?;
                        return Ok((serde_json::from_value(value)?, converting));
                    }
                }
            }
        })
        .map_err(|e| RemoteError::new(ErrorCode::Other("scanner".into()), e.to_string()))
    }
    fn stop(&mut self, _scope: u64) {
        if let Some(flag) = self.running.take() {
            flag.store(false, Ordering::Release);
        }
    }
}

fn negative_params(request: SourceReport, film: Negative) -> Result<serde_json::Value> {
    let mut params = serde_json::to_value(request)?;
    params["negative"] = serde_json::to_value(film)?;
    Ok(params)
}

type SourceReply = Result<(Reported, Option<u32>)>;

impl ScannerSource {
    fn listen(
        &mut self,
        started: SourceStarted,
        mut send: impl FnMut(SourceReport, Option<Negative>) -> SourceReply + Send + 'static,
    ) -> Result<()> {
        fs::create_dir_all(&self.base)?;
        let inbox = tempfile::tempdir_in(&self.base)?;
        fs::write(inbox.path().join("catalog"), &started.catalog)?;
        let lock = File::create(inbox.path().join("active"))?;
        lock.try_lock()?;
        let running = Arc::new(AtomicBool::new(true));
        self.running = Some(running.clone());
        thread::Builder::new()
            .name("scanner source".into())
            .spawn(move || {
                while running.load(Ordering::Acquire) {
                    if let Ok(entries) = fs::read_dir(inbox.path()) {
                        for entry in entries.flatten() {
                            let dir = entry.path();
                            if !entry.file_type().is_ok_and(|ty| ty.is_dir())
                                || fs::rename(dir.join("request"), dir.join("processing")).is_err()
                            {
                                continue;
                            }
                            let result =
                                report(&mut send, &started, &dir).map_err(|e| format!("{e:#}"));
                            if let Ok(data) = serde_json::to_vec(&result) {
                                let _ = publish(&dir, "answer", &data);
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(150));
                }
                drop(lock);
            })?;
        Ok(())
    }
}

fn report(
    send: &mut impl FnMut(SourceReport, Option<Negative>) -> SourceReply,
    started: &SourceStarted,
    dir: &Path,
) -> Result<Receipt> {
    let Import(path, show, negative) = serde_json::from_slice(&fs::read(dir.join("processing"))?)?;
    ensure!(
        path.is_absolute()
            && path.is_file()
            && matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("tif" | "dng")
            ),
        "Missing or invalid scan"
    );
    let (result, converting) = send(
        SourceReport {
            source: started.source.clone(),
            scope: started.scope,
            folder: path.parent().context("No scan folder")?.into(),
            files: vec![path.clone()],
            show,
        },
        negative,
    )?;
    if let Some(file) = result.refused.first() {
        anyhow::bail!("RAWmakase refused the scan ({:?}).", file.reason);
    }
    let photo = result
        .photos
        .iter()
        .find(|p| p.path == path)
        .context("RAWmakase did not confirm the scan")?
        .photo;
    Ok(if negative.is_some() {
        Receipt::Negative { photo, converting }
    } else {
        Receipt::Added(photo)
    })
}

fn extension(base: PathBuf) -> Extension {
    Extension::new().source(
        "scanner",
        ScannerSource {
            base,
            running: None,
        },
    )
}

pub fn serve() -> Result<()> {
    extension(root()?).run()?;
    Ok(())
}

#[test]
fn library_inbox_tracks_the_live_catalog() -> Result<()> {
    use rawmakase_extension::protocol::method::ReportedPhoto;
    let base = tempfile::tempdir()?;
    let path = base.path().join("Frame 0123.dng");
    fs::write(&path, b"complete")?;
    let mut source = ScannerSource {
        base: base.path().to_owned(),
        running: None,
    };
    let expected = path.clone();
    source.listen(
        SourceStarted {
            source: "scanner".into(),
            scope: 42,
            catalog: "Test".into(),
        },
        move |report, film| {
            assert_eq!(report.scope, 42);
            assert_eq!(report.files, std::slice::from_ref(&expected));
            assert_eq!(film, Some(Negative::Bw));
            Ok((
                Reported {
                    added: 1,
                    photos: vec![ReportedPhoto {
                        path: expected.clone(),
                        photo: 12,
                    }],
                    refused: Vec::new(),
                },
                Some(1),
            ))
        },
    )?;
    let link = Library::find(base.path())?;
    assert_eq!(link.catalog, "Test");
    assert_eq!(
        link.add(&path, true, Some(Negative::Bw))?,
        Receipt::Negative {
            photo: 12,
            converting: Some(1)
        }
    );
    source.stop(42);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Library::find(base.path()).is_ok() {
        ensure!(Instant::now() < deadline, "source did not stop");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(link.add(&path, true, None).is_err());
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use rawmakase_extension::{
        ServeOptions,
        mock::MockHost,
        protocol::method::{AppEvent, SourceStopped},
    };
    #[test]
    fn report_only_one_complete_file_in_the_original_scope() -> Result<()> {
        let base = tempfile::tempdir()?;
        let path = base.path().join("Frame 0123.dng");
        fs::write(&path, b"complete")?;
        let expected = path.clone();
        let host = MockHost::start_with_options(
            extension(base.path().into()),
            ServeOptions { api: 3 },
            move |method, params| {
                assert_eq!(method, "source.report");
                let report: SourceReport = serde_json::from_value(params.clone()).unwrap();
                assert_eq!(report.scope, 42);
                assert_eq!(report.files, std::slice::from_ref(&expected));
                assert_eq!(report.folder, expected.parent().unwrap());
                assert!(report.show);
                Ok(
                    serde_json::json!({"added":1,"photos":[{"path":expected,"photo":12}],"refused":[]}),
                )
            },
        );
        host.hello()?;
        assert!(Library::find(base.path()).is_err());
        host.event(AppEvent::SourceStarted(SourceStarted {
            source: "scanner".into(),
            scope: 42,
            catalog: "Test".into(),
        }));
        let start = Instant::now();
        let link = loop {
            if let Ok(link) = Library::find(base.path()) {
                break link;
            }
            ensure!(start.elapsed() < Duration::from_secs(3), "no source");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(link.add(&path, true, None)?, Receipt::Added(12));
        host.event(AppEvent::SourceStopped(SourceStopped {
            source: "scanner".into(),
            scope: 42,
        }));
        while Library::find(base.path()).is_ok() {
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "source did not stop"
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert!(link.add(&path, true, None).is_err());
        Ok(())
    }
}

#[test]
fn report_accepts_only_completed_tiff_and_dng_paths() -> Result<()> {
    use rawmakase_extension::protocol::method::ReportedPhoto;
    let base = tempfile::tempdir()?;
    let started = SourceStarted {
        source: "scanner".into(),
        scope: 42,
        catalog: "Test".into(),
    };
    for suffix in ["dng", "tif", "png", "tmp"] {
        let path = base.path().join(format!("Frame 0001.{suffix}"));
        let mut send = |report: SourceReport, film: Option<Negative>| {
            assert_eq!(film, None);
            assert!(matches!(suffix, "dng" | "tif"));
            assert_eq!(report.scope, started.scope);
            assert_eq!(report.files, std::slice::from_ref(&path));
            assert_eq!(report.folder, base.path());
            assert!(report.show);
            Ok((
                Reported {
                    added: 1,
                    photos: vec![ReportedPhoto {
                        path: path.clone(),
                        photo: 22,
                    }],
                    refused: Vec::new(),
                },
                None,
            ))
        };
        fs::write(
            base.path().join("processing"),
            serde_json::to_vec(&(&path, true))?,
        )?;
        assert!(report(&mut send, &started, base.path()).is_err());
        fs::write(&path, b"finished")?;
        let result = report(&mut send, &started, base.path());
        if matches!(suffix, "dng" | "tif") {
            assert_eq!(result?, Receipt::Added(22));
        } else {
            assert!(result.is_err());
        }
    }
    Ok(())
}

#[test]
fn negative_request_distinguishes_legacy_editor_from_conversion() -> Result<()> {
    use serde_json::json;
    let base = tempfile::tempdir()?;
    let path = base.path().join("Frame 0001.dng");
    fs::write(&path, b"finished")?;
    let started = SourceStarted {
        source: "scanner".into(),
        scope: 42,
        catalog: "Test".into(),
    };
    assert_eq!(
        serde_json::to_value(Import(path.clone(), true, None))?,
        json!([path, true])
    );
    for (film, wire, converting) in [
        (Negative::Bw, "bw", None),
        (Negative::Color, "color", Some(0)),
        (Negative::Bw, "bw", Some(1)),
    ] {
        fs::write(
            base.path().join("processing"),
            serde_json::to_vec(&Import(path.clone(), false, Some(film)))?,
        )?;
        let mut send = |report: SourceReport, negative: Option<Negative>| {
            let params = negative_params(report, negative.unwrap())?;
            assert_eq!(params["negative"], wire);
            assert_eq!(params["files"], json!([path]));
            Ok((
                serde_json::from_value(
                    json!({"added":1,"photos":[{"path":path,"photo":12}],"refused":[]}),
                )?,
                converting,
            ))
        };
        let result = report(&mut send, &started, base.path())?;
        let received: Receipt = serde_json::from_slice(&serde_json::to_vec(&result)?)?;
        assert_eq!(
            received,
            Receipt::Negative {
                photo: 12,
                converting
            }
        );
    }
    Ok(())
}
