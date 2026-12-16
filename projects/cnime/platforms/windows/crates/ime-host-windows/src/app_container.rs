//! Endpoints for TIPs inside AppContainers (docs/156, docs/158).
//!
//! Windows resolves an AppContainer's `\\.\pipe\LOCAL\` names inside that container's own
//! namespace, so a TIP loaded by a sandboxed process (Windows Search's `SearchHost.exe`, Xbox
//! Game Bar, Store apps) never reaches the desktop endpoints and types only raw letters. The Host
//! also listens on one data and one control endpoint outside `LOCAL\`: every AppContainer may
//! open them and none can create them, and the IPC library sends a client that runs inside an
//! AppContainer there. Every AppContainer is served alike, without a list of packages (the user's
//! choice, 2026-11-25). These endpoints withhold Shutdown.
//!
//! A TIP inside a container reads its preferences from the container's own `LOCALAPPDATA`, where
//! the user's file is not. For every container whose TIP has connected, the Host keeps a copy
//! there: every preference, no custom phrases (the Host matches those itself), and only the
//! per-application Chinese/English modes of the programs seen in that container.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ime_ipc_protocol::CAPABILITY_SHUTDOWN;
use ime_ipc_windows::{ClientIdentity, EndpointIdentity, PipeClient, PipeServer, TransportError};
use ime_preferences_windows::Configuration;

use super::{
    ClientAdmission, ControlEndpoint, DataEndpointShared, Options, run_candidate_ui_listener,
    run_control_listener, run_data_listener,
};

/// How long shutdown waits for the woken listener threads before leaving them to process exit.
const STOP_WAIT: Duration = Duration::from_secs(1);
/// How often the container copies of the preferences are brought up to date.
const CONFIG_POLL: Duration = Duration::from_secs(1);

pub(crate) struct Endpoints {
    data: JoinHandle<()>,
    control: JoinHandle<()>,
    candidate_ui: Option<JoinHandle<()>>,
}

/// The containers whose TIPs have connected, by AppContainer SID, with the program image names
/// seen in each.
type Containers = Arc<Mutex<BTreeMap<String, BTreeSet<String>>>>;

/// Starts the AppContainer data and control listeners, and the copies of the preferences their
/// TIPs read. When they cannot start, that is logged and desktop input goes on without them.
pub(crate) fn start(
    options: &Options,
    data: &Arc<DataEndpointShared>,
    control: &ControlEndpoint,
    supported_capabilities: u64,
) -> Option<Endpoints> {
    match start_endpoints(options, data, control, supported_capabilities) {
        Ok((endpoints, pipe)) => {
            println!("app_container_endpoint status=listening pipe={pipe}");
            Some(endpoints)
        }
        Err(error) => {
            println!("app_container_endpoint status=unavailable reason={error}");
            None
        }
    }
}

fn start_endpoints(
    options: &Options,
    data: &Arc<DataEndpointShared>,
    control: &ControlEndpoint,
    supported_capabilities: u64,
) -> Result<(Endpoints, String), Box<dyn Error>> {
    let scope = options.endpoint_scope.clone();
    // The TIP checks which user runs the server before it sends anything; inside a container it
    // can only do that if this process and its token let AppContainers look.
    ime_ipc_windows::allow_app_container_server_checks()?;
    let data_listener = PipeServer::create_app_containers_data(scope.as_deref(), true)?;
    let control_listener = PipeServer::create_app_containers_control(scope.as_deref())?;
    let pipe = data_listener.endpoint().pipe_name.clone();
    let containers = Containers::default();
    let note: ClientAdmission = {
        let containers = Arc::clone(&containers);
        Arc::new(move |client: &ClientIdentity| {
            note_client(&containers, client);
            true
        })
    };

    let data_shared = Arc::clone(data);
    let data_scope = scope.clone();
    let data_note = Arc::clone(&note);
    let data_thread = thread::Builder::new()
        .name("cnime-host-app-container-data".to_owned())
        .spawn(move || {
            let create = || PipeServer::create_app_containers_data(data_scope.as_deref(), false);
            if let Err(error) = run_data_listener(
                &data_shared,
                data_listener,
                &create,
                supported_capabilities & !CAPABILITY_SHUTDOWN,
                Some(&data_note),
            ) {
                println!("app_container_endpoint status=stopped role=data reason={error}");
            }
        })?;

    let mut control_endpoint = control.clone();
    control_endpoint.allow_shutdown = false;
    control_endpoint.admit = Some(note);
    let control_scope = scope.clone();
    let control_thread = thread::Builder::new()
        .name("cnime-host-app-container-control".to_owned())
        .spawn(move || {
            let create = || {
                PipeServer::create_additional_app_containers_control(control_scope.as_deref())
            };
            if let Err(error) = run_control_listener(control_listener, &create, &control_endpoint) {
                println!("app_container_endpoint status=stopped role=control reason={error}");
            }
        })?;

    let candidate_ui_thread = if let Some(hub) = data.hosted_candidate_hub.clone() {
        let cui_listener = PipeServer::create_app_containers_candidate_ui(scope.as_deref(), true)?;
        let cui_scope = scope.clone();
        let cui_shutting_down = Arc::clone(&data.shutting_down);
        let cui_io_timeout = options.io_timeout;
        let cui_expected_pid = options.expected_client_pid;
        let cui_generation_id = data.engine_generation_id;
        Some(
            thread::Builder::new()
                .name("cnime-host-app-container-cui".to_owned())
                .spawn(move || {
                    let create = || {
                        PipeServer::create_app_containers_candidate_ui(cui_scope.as_deref(), false)
                    };
                    if let Err(error) = run_candidate_ui_listener(
                        cui_listener,
                        &create,
                        &hub,
                        &cui_shutting_down,
                        cui_io_timeout,
                        cui_expected_pid,
                        cui_generation_id,
                        supported_capabilities & !CAPABILITY_SHUTDOWN,
                    ) {
                        println!(
                            "app_container_endpoint status=stopped role=candidate_ui reason={error}"
                        );
                    }
                })?,
        )
    } else {
        None
    };

    if let Some(source) = options.input_config.clone() {
        let shutting_down = Arc::clone(&data.shutting_down);
        thread::Builder::new()
            .name("cnime-host-app-container-config".to_owned())
            .spawn(move || keep_config_copies(&source, &containers, &shutting_down))?;
    }
    Ok((
        Endpoints {
            data: data_thread,
            control: control_thread,
            candidate_ui: candidate_ui_thread,
        },
        pipe,
    ))
}

/// Remembers a client's container and program, for that container's copy of the preferences.
/// Every client is served; a desktop process that opens these endpoints is noted nowhere.
fn note_client(containers: &Containers, client: &ClientIdentity) {
    let Some(sid) = client.app_container_sid.as_ref() else {
        return;
    };
    let image = process_image(client.process_id)
        .as_deref()
        .and_then(image_name);
    let mut containers = containers.lock().unwrap_or_else(PoisonError::into_inner);
    let images = containers.entry(sid.clone()).or_default();
    if let Some(image) = image {
        images.insert(image);
    }
}

fn process_image(process_id: u32) -> Option<PathBuf> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    // SAFETY: a read-only query of a process id the kernel reported for this pipe client.
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
    let mut text = vec![0_u16; 32_768];
    let mut length = u32::try_from(text.len()).ok()?;
    // SAFETY: the buffer and its length are valid for the call.
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(text.as_mut_ptr()),
            &raw mut length,
        )
    };
    // SAFETY: this function opened the handle and closes it once.
    let _ = unsafe { CloseHandle(process) };
    result.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(
        &text[..usize::try_from(length).ok()?],
    )))
}

fn image_name(path: &Path) -> Option<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
}

/// Where a TIP inside the container looks for its preferences (its `LOCALAPPDATA` is the
/// container folder; see `ime_preferences_windows::profile_path`).
fn container_config_path(container_folder: &Path) -> PathBuf {
    container_folder.join("MaNongIme").join("input-config.json")
}

/// What one container's TIP may read of the user's preferences: all of them, except the custom
/// phrases (used only by the Host) and other applications' remembered modes.
pub(crate) fn container_document(
    source: &Configuration,
    images: &BTreeSet<String>,
) -> Configuration {
    let mut document = source.clone();
    document.preferences.phrases.clear();
    document
        .preferences
        .app_modes
        .retain(|name, _| images.contains(name));
    document
}

/// Keeps each connected container's copy equal to the user's preferences, until shutdown. Every
/// writer of the preferences (TIP mode updates, the settings window) ends in the user's file, so
/// following that file covers them all; a copy that went missing is written again.
fn keep_config_copies(source: &Path, containers: &Containers, shutting_down: &AtomicBool) {
    let mut paths = BTreeMap::<String, Option<PathBuf>>::new();
    let mut written = BTreeMap::<String, Vec<u8>>::new();
    let mut reported = BTreeSet::<String>::new();
    while !shutting_down.load(Ordering::Acquire) {
        let known = containers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // A file being replaced may not parse for a moment; the copies keep the last version.
        if !known.is_empty()
            && let Ok(config) = ime_preferences_windows::read(source)
        {
            for (sid, images) in &known {
                let path = paths.entry(sid.clone()).or_insert_with(|| {
                    ime_ipc_windows::app_container_folder(sid)
                        .ok()
                        .map(|folder| container_config_path(&folder))
                });
                let Some(path) = path.as_ref() else {
                    if reported.insert(sid.clone()) {
                        println!(
                            "app_container_config sid={sid} status=unavailable reason=no container folder"
                        );
                    }
                    continue;
                };
                let Ok(mut bytes) = serde_json::to_vec_pretty(&container_document(&config, images))
                else {
                    continue;
                };
                bytes.push(b'\n');
                if written.get(sid) == Some(&bytes) && path.exists() {
                    continue;
                }
                match write_replacing(path, &bytes) {
                    Ok(()) => {
                        if !written.contains_key(sid) {
                            let programs = images.iter().cloned().collect::<Vec<_>>().join(",");
                            println!(
                                "app_container_config sid={sid} programs={programs} status=written"
                            );
                        }
                        written.insert(sid.clone(), bytes);
                    }
                    Err(error) => {
                        if reported.insert(sid.clone()) {
                            println!(
                                "app_container_config sid={sid} status=unavailable reason={error}"
                            );
                        }
                    }
                }
            }
        }
        let wake = Instant::now() + CONFIG_POLL;
        while Instant::now() < wake && !shutting_down.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Rejects junctions/symlinks along `path` or at its leaf using `FILE_ATTRIBUTE_REPARSE_POINT`.
fn ensure_no_reparse_point(path: &Path) -> io::Result<()> {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing to traverse reparse point: {}", path.display()),
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn ensure_ancestors_safe(folder_root: Option<&Path>, parent: &Path) -> io::Result<()> {
    let mut ancestors: Vec<&Path> = parent.ancestors().collect();
    ancestors.reverse();
    let start_idx = if let Some(root) = folder_root {
        ancestors
            .iter()
            .position(|ancestor| *ancestor == root)
            .unwrap_or(0)
    } else {
        0
    };
    for ancestor in &ancestors[start_idx..] {
        ensure_no_reparse_point(ancestor)?;
    }
    Ok(())
}

/// Writes beside the target, then replaces it, so the TIP never reads half a file.
fn write_replacing(path: &Path, bytes: &[u8]) -> io::Result<()> {
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("config copy path has no parent"))?;
    let folder_root = parent.parent().and_then(|p| p.parent());
    ensure_ancestors_safe(folder_root, parent)?;
    fs::create_dir_all(parent)?;
    ensure_ancestors_safe(folder_root, parent)?;
    let temporary = path.with_extension("json.host-tmp");
    ensure_no_reparse_point(&temporary)?;
    ensure_no_reparse_point(path)?;
    {
        let mut temp_file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&temporary)?;
        temp_file.write_all(bytes)?;
        temp_file.sync_all()?;
    }
    fs::rename(&temporary, path)
}

/// Wakes the listeners after `shutting_down` is set, so they see it and return. A listener that
/// does not return within [`STOP_WAIT`] is left to process exit rather than holding up shutdown.
pub(crate) fn stop(endpoints: Option<Endpoints>, options: &Options, io_timeout: Duration) {
    let Some(endpoints) = endpoints else {
        return;
    };
    let scope = options.endpoint_scope.as_deref();
    for identity in [
        EndpointIdentity::current_for_app_containers(scope),
        EndpointIdentity::current_control_for_app_containers(scope),
        EndpointIdentity::current_candidate_ui_for_app_containers(scope),
    ]
    .into_iter()
    .flatten()
    {
        let _wake: Result<PipeClient, TransportError> =
            PipeClient::connect_endpoint(&identity, io_timeout);
    }
    let deadline = Instant::now() + STOP_WAIT;
    for handle in [Some(endpoints.data), Some(endpoints.control), endpoints.candidate_ui]
        .into_iter()
        .flatten()
    {
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_copy_keeps_preferences_but_not_phrases_or_other_apps_modes() {
        let mut source = Configuration::default();
        source.preferences.appearance.page_size = 7;
        source.preferences.general.page_keys = 2;
        source.preferences.general.remember_app_mode = true;
        source
            .preferences
            .phrases
            .push(ime_preferences_windows::Phrase {
                code: "dz".to_owned(),
                text: "某处地址".to_owned(),
            });
        source
            .preferences
            .app_modes
            .insert("searchhost.exe".to_owned(), false);
        source
            .preferences
            .app_modes
            .insert("telegram.exe".to_owned(), true);
        let images = BTreeSet::from(["searchhost.exe".to_owned()]);
        let copy = container_document(&source, &images);
        assert!(copy.preferences.phrases.is_empty());
        assert_eq!(
            copy.preferences.app_modes.keys().collect::<Vec<_>>(),
            ["searchhost.exe"]
        );
        assert_eq!(copy.preferences.appearance.page_size, 7);
        assert_eq!(copy.preferences.general.page_keys, 2);
        assert!(!copy.mode_for_application("searchhost.exe"));
        copy.validate()
            .expect("the copy stays a valid preferences file");
        // What the TIP reads back is what was written.
        let text = serde_json::to_vec(&copy).unwrap();
        assert_eq!(
            serde_json::from_slice::<Configuration>(&text).unwrap(),
            copy
        );
    }

    #[test]
    fn the_container_copy_is_where_the_tip_inside_looks() {
        let folder = Path::new(r"C:\Users\u\AppData\Local\Packages\P_x\AC");
        assert_eq!(
            container_config_path(folder),
            Path::new(r"C:\Users\u\AppData\Local\Packages\P_x\AC\MaNongIme\input-config.json")
        );
    }

    #[test]
    fn only_app_container_clients_are_noted_with_their_programs() {
        let containers = Containers::default();
        let desktop = ClientIdentity {
            process_id: std::process::id(),
            session_id: 0,
            user_sid: String::new(),
            app_container_sid: None,
        };
        note_client(&containers, &desktop);
        assert!(containers.lock().unwrap().is_empty());
        let sid = "S-1-15-2-1-2-3-4-5-6-7".to_owned();
        let contained = ClientIdentity {
            app_container_sid: Some(sid.clone()),
            ..desktop
        };
        note_client(&containers, &contained);
        note_client(&containers, &contained);
        let noted = containers.lock().unwrap().clone();
        let this_program = std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(image_name)
            .expect("test executable name");
        assert_eq!(
            noted,
            BTreeMap::from([(sid, BTreeSet::from([this_program]))])
        );
    }

    #[test]
    fn write_replacing_refuses_to_write_through_directory_junction() {
        let root = std::env::temp_dir().join(format!(
            "cnime-appc-junction-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let outside = root.join("outside");
        let container_root = root.join("container");
        let app_data = container_root.join("AppData");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&app_data).unwrap();
        let junction_local = app_data.join("Local");
        let status = std::process::Command::new("cmd")
            .args([
                "/c",
                "mklink",
                "/J",
                &junction_local.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status()
            .expect("invoke cmd mklink /J");
        assert!(status.success(), "mklink /J failed");
        let target = junction_local.join("MaNongIme").join("input-config.json");
        let err = write_replacing(&target, b"{}").expect_err("must reject junction");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!outside.join("MaNongIme").exists());
        let _ = fs::remove_dir_all(&root);
    }
}
