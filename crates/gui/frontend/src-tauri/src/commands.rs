use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::State;

use bpfs_core::append::AppendPoint;
use bpfs_core::progress::{Monitor, Phase, Progress};
use bpfs_core::signing::{PublicKey, SnapshotSigner};
use bpfs_core::types::enums::CompressionType;
use bpfs_core::util::{format_bytes, to_hex};
use bpfs_pack::pack::{pack_into_file, PackOptions};
use bpfs_pack::policy::compression::DefaultCompressionPolicy;
use bpfs_pack::scan::exclude::ExcludeRules;
use bpfs_read::iter::{current_files, current_symlinks, extract_files, Selection};
use bpfs_read::verify::{
    signed_generation_count, signing_warning, verify_blob_hashes, verify_integrity,
    verify_signatures,
};
use bpfs_read::{read_archive_with_monitor, Archive};
use bpfs_sign::{KeyKind, SignerOptions};

type ArchiveFile = Archive<BufReader<File>>;

const CANCELLED: &str = "cancelled";

fn map_err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn open_archive(path: &str, monitor: &dyn Monitor) -> Result<ArchiveFile, String> {
    let file = File::open(path).map_err(|e| format!("opening {path}: {e}"))?;
    read_archive_with_monitor(BufReader::new(file), monitor).map_err(map_err)
}

// ---------------------------------------------------------------------------
// Task plumbing: progress/log events, throttling and cancellation.

#[derive(Clone, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TaskEvent {
    Progress {
        phase: &'static str,
        done: u64,
        /// 0 when the total is unknown.
        total: u64,
        item: Option<String>,
        item_done: u64,
        item_total: u64,
    },
    Log {
        message: String,
    },
}

/// The cancel flag of the task currently running, if any.
#[derive(Default)]
pub struct TaskState {
    cancel: Mutex<Option<Arc<AtomicBool>>>,
}

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

fn phase_id(phase: Phase) -> &'static str {
    match phase {
        Phase::Opening => "opening",
        Phase::Scanning => "scanning",
        Phase::Hashing => "hashing",
        Phase::Packing => "packing",
        Phase::Verifying => "verifying",
        Phase::VerifyingContent => "verifyingContent",
        Phase::Extracting => "extracting",
    }
}

fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::Opening => "Opening archive",
        Phase::Scanning => "Scanning files",
        Phase::Hashing => "Checking file contents",
        Phase::Packing => "Compressing and writing",
        Phase::Verifying => "Verifying archive data",
        Phase::VerifyingContent => "Checking stored file contents",
        Phase::Extracting => "Restoring files",
    }
}

struct PhaseRun {
    phase: Phase,
    started: Instant,
    done: u64,
    total: u64,
}

struct MonitorState {
    last_emit: Option<Instant>,
    current: Option<PhaseRun>,
}

/// Forwards progress and log messages to the frontend and exposes the
/// task's cancel flag to the library.
struct ChannelMonitor {
    channel: Channel<TaskEvent>,
    cancel: Arc<AtomicBool>,
    state: Mutex<MonitorState>,
}

impl ChannelMonitor {
    fn send_log(&self, message: String) {
        let _ = self.channel.send(TaskEvent::Log { message });
    }

    /// Logs how the phase that just ended went.
    fn log_phase_end(&self, run: &PhaseRun) {
        let secs = run.started.elapsed().as_secs_f64();
        let message = match run.phase {
            Phase::Scanning => format!("Scanned {} items in {secs:.1} s", run.done),
            Phase::Opening => format!("Opened archive in {secs:.1} s"),
            _ => {
                let rate = if secs > 0.0 {
                    format!(", {}/s", format_bytes((run.done as f64 / secs) as u64))
                } else {
                    String::new()
                };
                format!(
                    "{} finished: {} in {secs:.1} s{rate}",
                    phase_label(run.phase),
                    format_bytes(run.done)
                )
            }
        };
        self.send_log(message);
    }

    /// Logs the end of the last phase; call once the task succeeds.
    fn finish(&self) {
        let run = self.state.lock().unwrap().current.take();
        if let Some(run) = run {
            self.log_phase_end(&run);
        }
    }
}

impl Monitor for ChannelMonitor {
    fn progress(&self, p: Progress<'_>) {
        // Skip rather than wait if another thread is reporting right now.
        let Ok(mut state) = self.state.try_lock() else {
            return;
        };
        let now = Instant::now();
        let phase_changed = state
            .current
            .as_ref()
            .is_none_or(|run| run.phase != p.phase);
        if phase_changed {
            if let Some(prev) = state.current.take() {
                self.log_phase_end(&prev);
            }
            self.send_log(format!("{}…", phase_label(p.phase)));
            state.current = Some(PhaseRun {
                phase: p.phase,
                started: now,
                done: 0,
                total: 0,
            });
        }
        if let Some(run) = state.current.as_mut() {
            run.done = p.done;
            run.total = p.total;
        }

        let finished = p.total > 0 && p.done >= p.total;
        let due = state
            .last_emit
            .is_none_or(|at| now - at >= PROGRESS_INTERVAL);
        if !(phase_changed || finished || due) {
            return;
        }
        state.last_emit = Some(now);
        let _ = self.channel.send(TaskEvent::Progress {
            phase: phase_id(p.phase),
            done: p.done,
            total: p.total,
            item: p.item.map(|i| i.path.to_string_lossy().into_owned()),
            item_done: p.item.map_or(0, |i| i.done),
            item_total: p.item.map_or(0, |i| i.total),
        });
    }

    fn log(&self, message: &str) {
        self.send_log(message.to_string());
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Runs `work` on a blocking thread as the single active task. Returns
/// `Err("cancelled")` if it failed after cancellation was requested.
async fn run_task<T, F>(
    state: &TaskState,
    channel: Channel<TaskEvent>,
    work: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&ChannelMonitor) -> Result<T, String> + Send + 'static,
{
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut slot = state.cancel.lock().unwrap();
        if slot.is_some() {
            return Err("another operation is already running".into());
        }
        *slot = Some(cancel.clone());
    }

    let monitor = ChannelMonitor {
        channel,
        cancel: cancel.clone(),
        state: Mutex::new(MonitorState {
            last_emit: None,
            current: None,
        }),
    };
    let result = tauri::async_runtime::spawn_blocking(move || {
        let result = work(&monitor);
        if result.is_ok() {
            monitor.finish();
        }
        result
    })
    .await
    .map_err(map_err)
    .and_then(|r| r);

    *state.cancel.lock().unwrap() = None;
    match result {
        Err(_) if cancel.load(Ordering::Relaxed) => Err(CANCELLED.into()),
        other => other,
    }
}

#[tauri::command]
pub fn cancel_task(state: State<'_, TaskState>) {
    if let Some(flag) = state.cancel.lock().unwrap().as_ref() {
        flag.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Signing keys

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SigningKeyDto {
    /// "file", "fido2", "sshPrivateKey", "sshAgent" or "pkcs11".
    pub kind: &'static str,
    /// e.g. "Ed25519" or "SSH sk-ssh-ed25519@openssh.com".
    pub algorithm: String,
    /// The public key, as `verify --public-key` and the Verify page read it.
    pub public_key: String,
    pub needs_pin: bool,
}

/// What a signing key string names, and its public key. Needs no PIN.
#[tauri::command]
pub async fn signing_key_info(spec: String) -> Result<SigningKeyDto, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let kind = bpfs_sign::key_kind(&spec).map_err(map_err)?;
        let public = bpfs_sign::public_key(&spec).map_err(map_err)?;
        Ok(SigningKeyDto {
            kind: match kind {
                KeyKind::File => "file",
                KeyKind::Fido2 => "fido2",
                KeyKind::SshPrivateKey => "sshPrivateKey",
                KeyKind::SshAgent => "sshAgent",
                KeyKind::Pkcs11 => "pkcs11",
            },
            algorithm: public.to_string(),
            public_key: public.to_text().trim_end().to_string(),
            needs_pin: kind.may_need_pin(&spec),
        })
    })
    .await
    .map_err(map_err)?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityKeySetupDto {
    /// Whether the system asks for the security key's PIN itself (Windows).
    /// If not, the page has to ask for it.
    pub system_asks_for_pin: bool,
}

#[tauri::command]
pub fn security_key_setup_info() -> SecurityKeySetupDto {
    SecurityKeySetupDto {
        system_asks_for_pin: bpfs_sign::fido2::system_asks_for_pin(),
    }
}

/// Makes a new key on a FIDO2 security key (asking for a touch) and saves
/// it as `path` and `path.pub`. Returns `path`, to sign with.
#[tauri::command]
pub async fn enroll_security_key(
    path: String,
    algorithm: String,
    require_pin: bool,
    resident: bool,
    pin: Option<String>,
) -> Result<String, String> {
    use bpfs_sign::fido2::{self, EnrollOptions, Fido2Algorithm};
    tauri::async_runtime::spawn_blocking(move || {
        let key_path = PathBuf::from(&path);
        let options = EnrollOptions {
            algorithm: match algorithm.as_str() {
                "ed25519" => Fido2Algorithm::Ed25519,
                _ => Fido2Algorithm::EcdsaP256,
            },
            require_pin,
            resident,
            pin: pin.filter(|p| !p.is_empty()),
            comment: key_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            ..Default::default()
        };
        if options.pin.is_none()
            && !fido2::system_asks_for_pin()
            && (require_pin || fido2::device_has_pin().map_err(map_err)?)
        {
            return Err("Enter the security key's PIN first".to_string());
        }
        let key = fido2::enroll(&options).map_err(map_err)?;
        fido2::write_key_files(&key, &key_path).map_err(map_err)?;
        Ok(path)
    })
    .await
    .map_err(map_err)?
}

/// Asks the plugged-in security key to prove it holds the key that signed
/// the archive at `path` (a touch), and returns that public key for Verify.
/// Needs no key file.
#[tauri::command]
pub async fn security_key_signer(path: String, pin: Option<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let archive = open_archive(&path, &bpfs_core::progress::NoMonitor)?;
        let candidates = bpfs_read::verify::named_signers(&archive);
        let pin = pin.filter(|p| !p.is_empty());
        if pin.is_none()
            && !bpfs_sign::fido2::system_asks_for_pin()
            && bpfs_sign::fido2::device_has_pin().map_err(map_err)?
        {
            return Err("Enter the security key's PIN on the Back up page first".to_string());
        }
        let key = bpfs_sign::fido2::find_held_key(&candidates, pin.as_deref()).map_err(map_err)?;
        Ok(key.to_text().trim_end().to_string())
    })
    .await
    .map_err(map_err)?
}

#[derive(Serialize)]
pub struct TokenKeyDto {
    pub uri: String,
    pub token: String,
    pub label: String,
    pub algorithm: String,
}

/// The keys on plugged-in PKCS#11 tokens (YubiKey PIV, smart cards).
#[tauri::command]
pub async fn list_token_keys(module: Option<String>) -> Result<Vec<TokenKeyDto>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let module = module.filter(|m| !m.trim().is_empty()).map(PathBuf::from);
        let keys = bpfs_sign::pkcs11::list_keys(module.as_deref()).map_err(map_err)?;
        Ok(keys
            .into_iter()
            .map(|k| TokenKeyDto {
                uri: k.uri,
                token: k.token,
                label: k.label,
                algorithm: k.algorithm,
            })
            .collect())
    })
    .await
    .map_err(map_err)?
}

// ---------------------------------------------------------------------------
// Back up

#[derive(Serialize)]
pub struct PackSummaryDto {
    pub generation_idx: u32,
    pub file_count: usize,
    pub dir_count: usize,
    pub blob_count: usize,
    pub new_blob_bytes: u64,
    pub bytes_written: usize,
    pub integrity_hash: String,
}

/// The key to sign a new snapshot with, and the token PIN if it needs one.
#[derive(Deserialize)]
pub struct SigningRequest {
    pub key: String,
    pub pin: Option<String>,
}

#[tauri::command]
pub async fn pack_archive(
    src: String,
    out: String,
    compression: String,
    exclude: Vec<String>,
    signing: Option<SigningRequest>,
    on_event: Channel<TaskEvent>,
    state: State<'_, TaskState>,
) -> Result<PackSummaryDto, String> {
    let compression = match compression.as_str() {
        "zstd" => CompressionType::Zstd,
        "brotli" => CompressionType::Brotli,
        "none" => CompressionType::None,
        other => return Err(format!("unknown compression {other}")),
    };
    let excludes = ExcludeRules::new(&exclude, &[]).map_err(|e| format!("{e:#}"))?;
    let signing = signing.filter(|s| !s.key.trim().is_empty());
    run_task(&state, on_event, move |monitor| {
        let signer = match signing {
            Some(SigningRequest { key, pin }) => {
                monitor.log(&format!("Opening signing key {}", bpfs_sign::redact(&key)));
                let options = SignerOptions {
                    pin: pin.filter(|p| !p.is_empty()),
                    interactive: false,
                };
                Some(bpfs_sign::open_signer(&key, &options).map_err(map_err)?)
            }
            None => None,
        };
        pack(
            &src,
            &out,
            compression,
            &excludes,
            signer.as_deref().map(|s| s as &dyn SnapshotSigner),
            monitor,
        )
    })
    .await
}

fn pack(
    src: &str,
    out: &str,
    compression: CompressionType,
    excludes: &ExcludeRules,
    signer: Option<&dyn SnapshotSigner>,
    monitor: &ChannelMonitor,
) -> Result<PackSummaryDto, String> {
    let out_path = Path::new(out);
    let appending = out_path.exists();
    monitor.log(&format!(
        "Backing up {src} to {out} ({})",
        if appending {
            "new snapshot"
        } else {
            "new archive"
        }
    ));

    let point = if appending {
        let archive = open_archive(out, monitor)?;
        let public = signer.and_then(|s| s.public_key());
        if let Some(warning) = signing_warning(&archive, public.as_ref(), signer.is_some()) {
            monitor.log(&format!("Warning: {warning}"));
        }
        let point = archive.append_point();
        monitor.log(&format!(
            "Archive has {} snapshots and {} stored blobs",
            point.generation_idx,
            point.blobs.len()
        ));
        point
    } else {
        AppendPoint::new_archive()
    };

    let policy = DefaultCompressionPolicy::default();
    let options = PackOptions {
        exclude: Some(excludes),
        signer,
        ..PackOptions::at(&point, &policy, compression)
    };
    let summary = pack_into_file(out_path, Path::new(src), appending, options, monitor)
        .map_err(|e| format!("{e:#}"))?;

    Ok(PackSummaryDto {
        generation_idx: point.generation_idx,
        file_count: summary.file_count,
        dir_count: summary.dir_count,
        blob_count: summary.blob_count,
        new_blob_bytes: summary.new_blob_bytes,
        bytes_written: summary.bytes_written,
        integrity_hash: to_hex(&summary.integrity_hash),
    })
}

// ---------------------------------------------------------------------------
// Browse, restore, verify

#[derive(Serialize)]
pub struct FileEntryDto {
    pub path: String,
    pub size: u64,
    /// Set for symlinks: where the link points.
    pub link_target: Option<String>,
}

#[derive(Serialize)]
pub struct SnapshotDto {
    /// 1-based.
    pub number: usize,
    /// Milliseconds since the UNIX epoch.
    pub created_ms: u64,
    pub file_count: usize,
    pub total_bytes: u64,
    pub new_bytes: u64,
    pub signed: bool,
}

#[tauri::command]
pub async fn list_snapshots(path: String) -> Result<Vec<SnapshotDto>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let archive = open_archive(&path, &bpfs_core::progress::NoMonitor)?;
        Ok(archive
            .snapshots()
            .into_iter()
            .map(|s| SnapshotDto {
                number: s.number,
                created_ms: s.created_at / 10_000,
                file_count: s.file_count,
                total_bytes: s.total_bytes,
                new_bytes: s.new_bytes,
                signed: s.signed,
            })
            .collect())
    })
    .await
    .map_err(map_err)?
}

/// Lists the files of snapshot `snapshot` (1-based), or the latest.
#[tauri::command]
pub async fn list_archive(
    path: String,
    snapshot: Option<usize>,
) -> Result<Vec<FileEntryDto>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let archive = open_archive(&path, &bpfs_core::progress::NoMonitor)?;
        let gen = archive.snapshot(snapshot).map_err(map_err)?;
        let resolved = current_files(gen).map_err(map_err)?;
        let mut out: Vec<FileEntryDto> = resolved
            .iter()
            .map(|r| FileEntryDto {
                path: r.path.to_string_lossy().into_owned(),
                size: gen.blobs[gen.files[r.file_idx].blob_idx as usize].raw_size,
                link_target: None,
            })
            .collect();
        out.extend(
            current_symlinks(gen)
                .map_err(map_err)?
                .into_iter()
                .map(|l| FileEntryDto {
                    path: l.path.to_string_lossy().into_owned(),
                    size: 0,
                    link_target: Some(l.target.to_string_lossy().into_owned()),
                }),
        );
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    })
    .await
    .map_err(map_err)?
}

#[tauri::command]
pub async fn extract_archive(
    path: String,
    dest: String,
    snapshot: Option<usize>,
    overwrite: bool,
    on_event: Channel<TaskEvent>,
    state: State<'_, TaskState>,
) -> Result<usize, String> {
    run_task(&state, on_event, move |monitor| {
        let which = snapshot.map_or("latest snapshot".to_string(), |n| format!("snapshot #{n}"));
        monitor.log(&format!("Restoring {which} of {path} to {dest}"));
        let archive = open_archive(&path, monitor)?;
        let gen = archive.snapshot(snapshot).map_err(map_err)?;
        let selection = Selection::all(gen).map_err(map_err)?;
        let summary = extract_files(
            &archive,
            gen,
            &selection,
            &PathBuf::from(&dest),
            overwrite,
            monitor,
        )
        .map_err(map_err)?;
        monitor.log(&format!(
            "Restored {} files ({}){}",
            summary.files,
            format_bytes(summary.bytes),
            match summary.symlinks {
                0 => String::new(),
                n => format!(" and {n} symlinks"),
            }
        ));
        Ok(summary.files)
    })
    .await
}

/// A public key pasted as text, or the path of a file holding one.
fn load_public_key(text: &str) -> Result<PublicKey, String> {
    if let Ok(key) = PublicKey::parse(text) {
        return Ok(key);
    }
    let contents = std::fs::read_to_string(text.trim())
        .map_err(|_| "the public key is not a valid key or a readable file".to_string())?;
    PublicKey::parse(&contents).map_err(map_err)
}

#[derive(Serialize)]
pub struct VerifyResultDto {
    pub generations: usize,
    pub ok: bool,
    pub message: String,
}

#[tauri::command]
pub async fn verify_archive(
    path: String,
    deep: bool,
    public_key: Option<String>,
    on_event: Channel<TaskEvent>,
    state: State<'_, TaskState>,
) -> Result<VerifyResultDto, String> {
    let public_key = match public_key.filter(|k| !k.trim().is_empty()) {
        Some(text) => Some(load_public_key(&text)?),
        None => None,
    };
    run_task(&state, on_event, move |monitor| {
        monitor.log(&format!(
            "Verifying {path}{}",
            if deep {
                " (including file contents)"
            } else {
                ""
            }
        ));
        let fail = |generations, message: String| {
            if monitor.is_cancelled() {
                return Err(CANCELLED.to_string());
            }
            monitor.log(&format!("Problem found: {message}"));
            Ok(VerifyResultDto {
                generations,
                ok: false,
                message,
            })
        };

        let archive = match open_archive(&path, monitor) {
            Ok(a) => a,
            Err(e) => return fail(0, e),
        };
        let generations = archive.generations.len();
        if let Err(e) = verify_integrity(&archive, monitor) {
            return fail(generations, e.to_string());
        }
        if deep {
            if let Err(e) = verify_blob_hashes(&archive, monitor) {
                return fail(generations, e.to_string());
            }
        }
        let message = match &public_key {
            Some(key) => {
                if let Err(e) = verify_signatures(&archive, key) {
                    return fail(generations, e.to_string());
                }
                monitor.log(&format!("Every snapshot is signed by the given {key} key"));
                "All snapshots are signed by the given key".to_string()
            }
            None => match signed_generation_count(&archive) {
                0 => "No snapshots are signed".to_string(),
                n => format!(
                    "{n} of {generations} snapshots are signed (add a public key to check them)"
                ),
            },
        };
        Ok(VerifyResultDto {
            generations,
            ok: true,
            message,
        })
    })
    .await
}
