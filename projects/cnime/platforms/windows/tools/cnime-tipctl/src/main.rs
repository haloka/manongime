use std::env;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};

use ime_tip_windows::{
    ENGINEERING_DISPLAY_NAME, LANGUAGE_PROFILE_GUID, PRODUCT_ICON_RESOURCE_INDEX,
    SIMPLIFIED_CHINESE_LANGID, TIP_CLSID,
};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, FreeLibrary, HMODULE,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::LibraryLoader::{
    DONT_RESOLVE_DLL_REFERENCES, GetProcAddress, LoadLibraryExW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, KEY_WRITE, REG_OPTION_NON_VOLATILE,
    REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
    GUID_TFCAT_TIP_KEYBOARD, GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
    GUID_TFCAT_TIPCAP_UIELEMENTENABLED, ITfCategoryMgr, ITfInputProcessorProfileMgr,
    ITfInputProcessorProfiles,
};
use windows::core::{GUID, IUnknown, PCSTR, PCWSTR};

type ToolResult<T> = Result<T, String>;

fn usage() -> &'static str {
    "cnime-tipctl self-check --dll ABSOLUTE_PATH\n\
cnime-tipctl register --dll ABSOLUTE_PATH       (requires administrator)\n\
cnime-tipctl enable-current-user                 (does not activate or set default)\n\
cnime-tipctl disable-current-user                (does not unregister)\n\
cnime-tipctl status [--json]\n\
cnime-tipctl unregister                         (requires administrator)\n"
}

struct ComApartment;

impl ComApartment {
    fn initialize() -> ToolResult<Self> {
        // SAFETY: this CLI owns its main thread and balances successful initialization in Drop.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map_err(|error| format!("COM initialization failed: {error}"))?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: construction succeeded on this same thread.
        unsafe { CoUninitialize() };
    }
}

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        // SAFETY: this handle came from RegCreateKeyExW and is closed exactly once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

#[derive(Clone, Debug)]
struct RegistrationStatus {
    com_path: Option<String>,
    profile: bool,
    profile_description: Option<String>,
    profile_icon_file: Option<String>,
    profile_icon_index: Option<u32>,
    profile_default_enabled: bool,
    profile_enabled: bool,
    keyboard_category: bool,
    display_attribute_category: bool,
    ui_element_category: bool,
    immersive_category: bool,
}

impl RegistrationStatus {
    fn profile_metadata_complete_for(&self, dll: &Path) -> bool {
        self.profile_description.as_deref() == Some(ENGINEERING_DISPLAY_NAME)
            && self
                .profile_icon_file
                .as_ref()
                .is_some_and(|value| path_text_matches(value, dll))
            && self.profile_icon_index == Some(PRODUCT_ICON_RESOURCE_INDEX)
    }

    fn complete(&self) -> bool {
        self.com_path
            .as_ref()
            .is_some_and(|path| self.profile_metadata_complete_for(Path::new(path)))
            && self.profile
            && self.profile_default_enabled
            && self.profile_enabled
            && self.keyboard_category
            && self.display_attribute_category
            && self.ui_element_category
            && self.immersive_category
    }

    fn complete_for(&self, dll: &Path) -> bool {
        self.com_path
            .as_ref()
            .is_some_and(|value| path_text_matches(value, dll))
            && self.profile
            && self.profile_metadata_complete_for(dll)
            && self.profile_default_enabled
            && self.profile_enabled
            && self.keyboard_category
            && self.display_attribute_category
            && self.ui_element_category
            && self.immersive_category
    }

    fn print(&self) {
        println!(
            "com={} path={}",
            self.com_path.is_some(),
            self.com_path.as_deref().unwrap_or("<missing>")
        );
        println!("profile={}", self.profile);
        println!(
            "profile.description={}",
            self.profile_description.as_deref().unwrap_or("<missing>")
        );
        println!(
            "profile.icon_file={}",
            self.profile_icon_file.as_deref().unwrap_or("<missing>")
        );
        println!(
            "profile.icon_index={}",
            self.profile_icon_index
                .map_or_else(|| "<missing>".to_owned(), |value| value.to_string())
        );
        println!("profile.default_enabled={}", self.profile_default_enabled);
        println!("profile.enabled={}", self.profile_enabled);
        println!("category.keyboard={}", self.keyboard_category);
        println!(
            "category.display_attribute={}",
            self.display_attribute_category
        );
        println!("category.ui_element={}", self.ui_element_category);
        println!("category.immersive={}", self.immersive_category);
        println!("complete={}", self.complete());
    }

    fn print_json(&self) {
        println!(
            "{{\"com\":{},\"path\":{},\"profile\":{},\"profile_description\":{},\"profile_icon_file\":{},\"profile_icon_index\":{},\"profile_default_enabled\":{},\"profile_enabled\":{},\"category_keyboard\":{},\"category_display_attribute\":{},\"category_ui_element\":{},\"category_immersive\":{},\"complete\":{}}}",
            self.com_path.is_some(),
            json_string(self.com_path.as_deref()),
            self.profile,
            json_string(self.profile_description.as_deref()),
            json_string(self.profile_icon_file.as_deref()),
            self.profile_icon_index
                .map_or_else(|| "null".to_owned(), |value| value.to_string()),
            self.profile_default_enabled,
            self.profile_enabled,
            self.keyboard_category,
            self.display_attribute_category,
            self.ui_element_category,
            self.immersive_category,
            self.complete()
        );
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(2);
    }
}

fn run() -> ToolResult<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let Some(command) = arguments.first().map(String::as_str) else {
        return Err(usage().to_owned());
    };
    match command {
        "help" | "--help" | "-h" => {
            print!("{}", usage());
            Ok(())
        }
        "self-check" => {
            let dll = required_dll(&arguments[1..])?;
            self_check(&dll)
        }
        "register" => {
            let dll = required_dll(&arguments[1..])?;
            register(&dll)
        }
        "enable-current-user" if arguments.len() == 1 => enable_current_user(),
        "disable-current-user" if arguments.len() == 1 => disable_current_user(),
        "status" if arguments.len() == 1 => status(false),
        "status" if arguments.len() == 2 && arguments[1] == "--json" => status(true),
        "unregister" if arguments.len() == 1 => unregister(),
        _ => Err(format!("invalid arguments\n{}", usage())),
    }
}

fn required_dll(arguments: &[String]) -> ToolResult<PathBuf> {
    if arguments.len() != 2 || arguments[0] != "--dll" {
        return Err(format!("expected --dll ABSOLUTE_PATH\n{}", usage()));
    }
    let path = PathBuf::from(&arguments[1]);
    if !path.is_absolute() {
        return Err("DLL path must be absolute".to_owned());
    }
    let path = path
        .canonicalize()
        .map_err(|error| format!("cannot resolve DLL path: {error}"))?;
    let path = without_verbatim_prefix(path);
    if !path.is_file() {
        return Err("DLL path is not a file".to_owned());
    }
    Ok(path)
}

fn self_check(dll: &Path) -> ToolResult<()> {
    verify_pe_x64(dll)?;
    verify_exports(dll)?;
    println!("self_check=passed");
    println!("identity={ENGINEERING_DISPLAY_NAME}");
    println!("clsid={}", guid_text(&TIP_CLSID));
    println!("profile={}", guid_text(&LANGUAGE_PROFILE_GUID));
    println!("langid=0x{SIMPLIFIED_CHINESE_LANGID:04X}");
    println!("dll={}", dll.display());
    println!("signature=not_verified (development signing gate remains open)");
    Ok(())
}

fn verify_pe_x64(dll: &Path) -> ToolResult<()> {
    let bytes = fs::read(dll).map_err(|error| format!("cannot read DLL: {error}"))?;
    if bytes.get(..2) != Some(b"MZ") {
        return Err("DLL is not a PE image (missing MZ)".to_owned());
    }
    let pe_offset = read_u32(&bytes, 0x3c)? as usize;
    if bytes.get(pe_offset..pe_offset.saturating_add(4)) != Some(b"PE\0\0") {
        return Err("DLL is not a PE image (missing PE signature)".to_owned());
    }
    let machine = read_u16(&bytes, pe_offset.saturating_add(4))?;
    if machine != 0x8664 {
        return Err(format!("DLL machine 0x{machine:04X} is not x64 (0x8664)"));
    }
    Ok(())
}

fn read_u16(bytes: &[u8], offset: usize) -> ToolResult<u16> {
    let value = bytes
        .get(offset..offset.saturating_add(2))
        .ok_or_else(|| "truncated PE header".to_owned())?;
    Ok(u16::from_le_bytes([value[0], value[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> ToolResult<u32> {
    let value = bytes
        .get(offset..offset.saturating_add(4))
        .ok_or_else(|| "truncated PE header".to_owned())?;
    Ok(u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}

fn verify_exports(dll: &Path) -> ToolResult<()> {
    let wide = wide_null(dll.as_os_str().to_string_lossy().as_ref());
    // SAFETY: the path is NUL-terminated; DONT_RESOLVE_DLL_REFERENCES avoids normal activation.
    let module =
        unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, DONT_RESOLVE_DLL_REFERENCES) }
            .map_err(|error| format!("cannot inspect DLL exports: {error}"))?;
    let result = verify_export(module, b"DllGetClassObject\0")
        .and_then(|()| verify_export(module, b"DllCanUnloadNow\0"));
    // SAFETY: module is a live handle from LoadLibraryExW and is released once.
    let free_result = unsafe { FreeLibrary(module) }
        .map_err(|error| format!("cannot release inspected DLL: {error}"));
    result.and(free_result)
}

fn verify_export(module: HMODULE, name: &'static [u8]) -> ToolResult<()> {
    // SAFETY: name is static and NUL-terminated; module is live for the call.
    let address = unsafe { GetProcAddress(module, PCSTR(name.as_ptr())) };
    if address.is_none() {
        return Err(format!(
            "required export is missing: {}",
            String::from_utf8_lossy(&name[..name.len() - 1])
        ));
    }
    Ok(())
}

fn register(dll: &Path) -> ToolResult<()> {
    if is_cargo_build_tree(dll) {
        return Err(
            "refusing to register a Cargo target\\debug or target\\release DLL; use install-m0-1.ps1"
                .to_owned(),
        );
    }
    self_check(dll)?;
    let _com = ComApartment::initialize()?;
    let before = registration_status()?;
    if before.complete_for(dll) {
        println!("register=no-op (already complete)");
        return Ok(());
    }

    match register_inner(dll) {
        Ok(after) => {
            after.print();
            Ok(())
        }
        Err(error) => {
            let rollback = restore_registration(&before);
            match rollback {
                Ok(()) => Err(format!(
                    "{error}. Previous registration state was restored."
                )),
                Err(rollback_error) => Err(format!(
                    "{error}. Registration rollback also failed: {rollback_error}"
                )),
            }
        }
    }
}

fn register_inner(dll: &Path) -> ToolResult<RegistrationStatus> {
    write_com_registration(dll).map_err(admin_hint)?;
    println!("registered=COM");

    let profiles: ITfInputProcessorProfileMgr = create_com(&CLSID_TF_InputProcessorProfiles)?;
    let icon_file = dll.as_os_str().to_string_lossy();
    set_profile_registration(
        &profiles,
        true,
        Some(ENGINEERING_DISPLAY_NAME),
        Some(&icon_file),
        PRODUCT_ICON_RESOURCE_INDEX,
    )?;
    println!("registered=profile");

    let user_profiles: ITfInputProcessorProfiles = create_com(&CLSID_TF_InputProcessorProfiles)?;
    set_default_profile_enabled(&user_profiles, true)?;
    println!("registered=profile.default_enabled");
    set_current_user_profile_enabled(&user_profiles, true)?;
    println!("registered=profile.current_user_enabled");

    let categories: ITfCategoryMgr = create_com(&CLSID_TF_CategoryMgr)?;
    set_category_registration(&categories, &GUID_TFCAT_TIP_KEYBOARD, true)?;
    println!("registered=category.keyboard");
    set_category_registration(&categories, &GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER, true)?;
    println!("registered=category.display_attribute");
    set_category_registration(&categories, &GUID_TFCAT_TIPCAP_UIELEMENTENABLED, true)?;
    println!("registered=category.ui_element");
    set_category_registration(&categories, &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT, true)?;
    println!("registered=category.immersive");

    let after = registration_status_with(&profiles, &user_profiles, &categories)?;
    if !after.complete_for(dll) {
        return Err("registration self-check is incomplete".to_owned());
    }
    Ok(after)
}

fn restore_registration(before: &RegistrationStatus) -> ToolResult<()> {
    let mut failures = Vec::new();
    if let Some(path) = before.com_path.as_deref()
        && let Err(error) = write_com_registration(Path::new(path))
    {
        failures.push(error);
    }
    match create_com::<ITfInputProcessorProfileMgr>(&CLSID_TF_InputProcessorProfiles) {
        Ok(profiles) => {
            match create_com::<ITfInputProcessorProfiles>(&CLSID_TF_InputProcessorProfiles) {
                Ok(user_profiles) => {
                    if before.profile {
                        if let Err(error) = set_profile_registration(
                            &profiles,
                            true,
                            before.profile_description.as_deref(),
                            before.profile_icon_file.as_deref(),
                            before.profile_icon_index.unwrap_or_default(),
                        ) {
                            failures.push(error);
                        }
                        if let Err(error) = set_default_profile_enabled(
                            &user_profiles,
                            before.profile_default_enabled,
                        ) {
                            failures.push(error);
                        }
                        if let Err(error) =
                            set_current_user_profile_enabled(&user_profiles, before.profile_enabled)
                        {
                            failures.push(error);
                        }
                    } else {
                        if let Err(error) = set_current_user_profile_enabled(&user_profiles, false)
                        {
                            failures.push(error);
                        }
                        if let Err(error) = set_default_profile_enabled(&user_profiles, false) {
                            failures.push(error);
                        }
                        if let Err(error) =
                            set_profile_registration(&profiles, false, None, None, 0)
                        {
                            failures.push(error);
                        }
                    }
                }
                Err(error) => failures.push(error),
            }
        }
        Err(error) => failures.push(error),
    }
    match create_com::<ITfCategoryMgr>(&CLSID_TF_CategoryMgr) {
        Ok(categories) => {
            for (category, should_exist) in [
                (&GUID_TFCAT_TIP_KEYBOARD, before.keyboard_category),
                (
                    &GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
                    before.display_attribute_category,
                ),
                (
                    &GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
                    before.ui_element_category,
                ),
                (
                    &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
                    before.immersive_category,
                ),
            ] {
                if let Err(error) = set_category_registration(&categories, category, should_exist) {
                    failures.push(error);
                }
            }
        }
        Err(error) => failures.push(error),
    }
    if before.com_path.is_none()
        && let Err(error) = delete_com_registration()
    {
        failures.push(error);
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

fn unregister() -> ToolResult<()> {
    let _com = ComApartment::initialize()?;
    let profiles: ITfInputProcessorProfileMgr = create_com(&CLSID_TF_InputProcessorProfiles)?;
    let user_profiles: ITfInputProcessorProfiles = create_com(&CLSID_TF_InputProcessorProfiles)?;
    let categories: ITfCategoryMgr = create_com(&CLSID_TF_CategoryMgr)?;

    if profile_registry_exists()? {
        set_current_user_profile_enabled(&user_profiles, false)?;
        set_default_profile_enabled(&user_profiles, false)?;
    }
    println!("unregistered=profile.enablement");

    if profile_registry_exists()? {
        // SAFETY: COM is initialized and identifiers are stable for the call.
        unsafe {
            profiles.UnregisterProfile(
                &TIP_CLSID,
                SIMPLIFIED_CHINESE_LANGID,
                &LANGUAGE_PROFILE_GUID,
                0,
            )
        }
        .map_err(|error| format!("profile removal failed: {error}"))?;
    }
    println!("unregistered=profile");

    if category_registry_residue_exists(&GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT)? {
        // SAFETY: COM is initialized and identifiers are stable for the call.
        unsafe {
            categories.UnregisterCategory(
                &TIP_CLSID,
                &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
                &TIP_CLSID,
            )
        }
        .map_err(|error| format!("immersive category removal failed: {error}"))?;
    }
    println!("unregistered=category.immersive");

    if category_registry_residue_exists(&GUID_TFCAT_TIPCAP_UIELEMENTENABLED)? {
        // SAFETY: COM is initialized and identifiers are stable for the call.
        unsafe {
            categories.UnregisterCategory(
                &TIP_CLSID,
                &GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
                &TIP_CLSID,
            )
        }
        .map_err(|error| format!("UIElement category removal failed: {error}"))?;
    }
    println!("unregistered=category.ui_element");

    if category_registry_residue_exists(&GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER)? {
        // SAFETY: COM is initialized and identifiers are stable for the call.
        unsafe {
            categories.UnregisterCategory(
                &TIP_CLSID,
                &GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
                &TIP_CLSID,
            )
        }
        .map_err(|error| format!("display category removal failed: {error}"))?;
    }
    println!("unregistered=category.display_attribute");

    if category_registry_residue_exists(&GUID_TFCAT_TIP_KEYBOARD)? {
        // SAFETY: COM is initialized and identifiers are stable for the call.
        unsafe { categories.UnregisterCategory(&TIP_CLSID, &GUID_TFCAT_TIP_KEYBOARD, &TIP_CLSID) }
            .map_err(|error| format!("keyboard category removal failed: {error}"))?;
    }
    println!("unregistered=category.keyboard");

    let category_residue = category_registry_residue_exists(&GUID_TFCAT_TIP_KEYBOARD)?
        || category_registry_residue_exists(&GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER)?
        || category_registry_residue_exists(&GUID_TFCAT_TIPCAP_UIELEMENTENABLED)?
        || category_registry_residue_exists(&GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT)?;
    if category_residue {
        // The supported category API remains the primary path. The tested
        // Windows 11 build can return success while retaining this TIP's exact
        // machine category subtree, so remove only that owned residue after
        // the profile is already gone.
        delete_category_registration_residue().map_err(admin_hint)?;
        println!("unregistered=category.registry_residue");
    }

    delete_com_registration().map_err(admin_hint)?;
    println!("unregistered=COM");
    drop(categories);
    drop(user_profiles);
    drop(profiles);
    let after = registration_status()?;
    after.print();
    if after.com_path.is_some()
        || after.profile
        || after.profile_default_enabled
        || after.profile_enabled
        || after.keyboard_category
        || after.display_attribute_category
        || after.ui_element_category
        || after.immersive_category
    {
        return Err("unregister self-check found residual state".to_owned());
    }
    Ok(())
}

fn status(json: bool) -> ToolResult<()> {
    let _com = ComApartment::initialize()?;
    let status = registration_status()?;
    if json {
        status.print_json();
    } else {
        status.print();
    }
    Ok(())
}

fn enable_current_user() -> ToolResult<()> {
    set_current_user_from_command(true)
}

fn disable_current_user() -> ToolResult<()> {
    set_current_user_from_command(false)
}

fn set_current_user_from_command(enabled: bool) -> ToolResult<()> {
    let _com = ComApartment::initialize()?;
    if !profile_registry_exists()? {
        return if enabled {
            Err("cannot enable current user because the CNIME profile is not registered".to_owned())
        } else {
            println!("profile.current_user_enabled=false (profile already absent)");
            Ok(())
        };
    }
    let profiles: ITfInputProcessorProfiles = create_com(&CLSID_TF_InputProcessorProfiles)?;
    set_current_user_profile_enabled(&profiles, enabled)?;
    if profile_enabled(&profiles)? != enabled {
        return Err("current-user profile enablement change did not persist".to_owned());
    }
    println!("profile.current_user_enabled={enabled}");
    println!("default_input_method_changed=false");
    Ok(())
}

fn registration_status() -> ToolResult<RegistrationStatus> {
    let profiles: ITfInputProcessorProfileMgr = create_com(&CLSID_TF_InputProcessorProfiles)?;
    let user_profiles: ITfInputProcessorProfiles = create_com(&CLSID_TF_InputProcessorProfiles)?;
    let categories: ITfCategoryMgr = create_com(&CLSID_TF_CategoryMgr)?;
    registration_status_with(&profiles, &user_profiles, &categories)
}

fn registration_status_with(
    _profiles: &ITfInputProcessorProfileMgr,
    user_profiles: &ITfInputProcessorProfiles,
    categories: &ITfCategoryMgr,
) -> ToolResult<RegistrationStatus> {
    Ok(RegistrationStatus {
        com_path: read_com_registration()?,
        profile: profile_registry_exists()?,
        profile_description: read_registry_string_hklm(&profile_subkey(), "Description")?,
        profile_icon_file: read_registry_string_hklm(&profile_subkey(), "IconFile")?,
        profile_icon_index: read_registry_dword_hklm(&profile_subkey(), "IconIndex")?,
        profile_default_enabled: profile_default_enabled()?,
        profile_enabled: profile_enabled(user_profiles)?,
        keyboard_category: category_exists(categories, &GUID_TFCAT_TIP_KEYBOARD)?,
        display_attribute_category: category_exists(
            categories,
            &GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
        )?,
        ui_element_category: category_exists(categories, &GUID_TFCAT_TIPCAP_UIELEMENTENABLED)?,
        immersive_category: category_exists(categories, &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT)?,
    })
}

fn create_com<T: windows::core::Interface>(clsid: &GUID) -> ToolResult<T> {
    // SAFETY: the caller initialized COM; aggregation is not requested.
    unsafe { CoCreateInstance(clsid, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
        .map_err(|error| format!("cannot create Windows TSF service: {error}"))
}

fn profile_enabled(profiles: &ITfInputProcessorProfiles) -> ToolResult<bool> {
    // SAFETY: COM is initialized and the stable profile identifiers are valid.
    unsafe {
        profiles.IsEnabledLanguageProfile(
            &TIP_CLSID,
            SIMPLIFIED_CHINESE_LANGID,
            &LANGUAGE_PROFILE_GUID,
        )
    }
    .map(|enabled| enabled.as_bool())
    .map_err(|error| format!("current-user profile status failed: {error}"))
}

fn set_profile_registration(
    profiles: &ITfInputProcessorProfileMgr,
    should_exist: bool,
    description: Option<&str>,
    icon_file: Option<&str>,
    icon_index: u32,
) -> ToolResult<()> {
    let exists = profile_registry_exists()?;
    if should_exist {
        let description = description.ok_or("profile description is required")?;
        let metadata_matches = exists
            && read_registry_string_hklm(&profile_subkey(), "Description")?.as_deref()
                == Some(description)
            && match icon_file {
                Some(icon_file) => {
                    read_registry_string_hklm(&profile_subkey(), "IconFile")?
                        .is_some_and(|value| path_text_matches(&value, Path::new(icon_file)))
                        && read_registry_dword_hklm(&profile_subkey(), "IconIndex")?
                            == Some(icon_index)
                }
                None => read_registry_string_hklm(&profile_subkey(), "IconFile")?.is_none(),
            };
        if metadata_matches {
            return Ok(());
        }
        if exists {
            // SAFETY: identifiers are stable. Refreshing the same profile is required because
            // RegisterProfile metadata is otherwise retained by the existing registration.
            unsafe {
                profiles.UnregisterProfile(
                    &TIP_CLSID,
                    SIMPLIFIED_CHINESE_LANGID,
                    &LANGUAGE_PROFILE_GUID,
                    0,
                )
            }
            .map_err(|error| format!("profile metadata refresh removal failed: {error}"))?;
        }
        let description: Vec<u16> = description.encode_utf16().collect();
        let icon_file: Vec<u16> = icon_file.unwrap_or_default().encode_utf16().collect();
        // SAFETY: COM is initialized and all identifiers and slices live for the call.
        unsafe {
            profiles.RegisterProfile(
                &TIP_CLSID,
                SIMPLIFIED_CHINESE_LANGID,
                &LANGUAGE_PROFILE_GUID,
                &description,
                &icon_file,
                icon_index,
                HKL::default(),
                0,
                true,
                0,
            )
        }
        .map_err(|error| format!("profile registration failed: {error}"))
    } else if !exists {
        Ok(())
    } else {
        // SAFETY: COM is initialized and identifiers are stable for the call.
        unsafe {
            profiles.UnregisterProfile(
                &TIP_CLSID,
                SIMPLIFIED_CHINESE_LANGID,
                &LANGUAGE_PROFILE_GUID,
                0,
            )
        }
        .map_err(|error| format!("profile removal failed: {error}"))
    }
}

fn set_default_profile_enabled(
    profiles: &ITfInputProcessorProfiles,
    enabled: bool,
) -> ToolResult<()> {
    if !profile_registry_exists()? {
        return if enabled {
            Err("cannot set default profile enablement before registration".to_owned())
        } else {
            Ok(())
        };
    }
    // SAFETY: COM is initialized and the stable profile identifiers are valid.
    unsafe {
        profiles.EnableLanguageProfileByDefault(
            &TIP_CLSID,
            SIMPLIFIED_CHINESE_LANGID,
            &LANGUAGE_PROFILE_GUID,
            enabled,
        )
    }
    .map_err(|error| format!("default profile enablement failed: {error}"))
}

fn set_current_user_profile_enabled(
    profiles: &ITfInputProcessorProfiles,
    enabled: bool,
) -> ToolResult<()> {
    if !profile_registry_exists()? {
        return if enabled {
            Err("cannot enable current-user profile before registration".to_owned())
        } else {
            Ok(())
        };
    }
    // SAFETY: COM is initialized and the stable profile identifiers are valid.
    unsafe {
        profiles.EnableLanguageProfile(
            &TIP_CLSID,
            SIMPLIFIED_CHINESE_LANGID,
            &LANGUAGE_PROFILE_GUID,
            enabled,
        )
    }
    .map_err(|error| format!("current-user profile enablement failed: {error}"))
}

fn profile_registry_exists() -> ToolResult<bool> {
    registry_key_exists_hklm(&profile_subkey())
}

fn profile_default_enabled() -> ToolResult<bool> {
    Ok(read_registry_dword_hklm(&profile_subkey(), "Enable")?.is_some_and(|value| value != 0))
}

fn profile_subkey() -> String {
    format!(
        "SOFTWARE\\Microsoft\\CTF\\TIP\\{}\\LanguageProfile\\0x{:08X}\\{}",
        guid_text(&TIP_CLSID),
        SIMPLIFIED_CHINESE_LANGID,
        guid_text(&LANGUAGE_PROFILE_GUID)
    )
}

fn registry_key_exists_hklm(subkey: &str) -> ToolResult<bool> {
    let subkey = wide_null(subkey);
    let mut key = HKEY::default();
    // SAFETY: the subkey is NUL-terminated and output storage is valid.
    let result = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ | KEY_WOW64_64KEY,
            &mut key,
        )
    };
    if result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND {
        return Ok(false);
    }
    result
        .ok()
        .map_err(|error| format!("cannot inspect TSF registry key: {error}"))?;
    let key = RegistryKey(key);
    drop(key);
    Ok(true)
}

fn read_registry_dword_hklm(subkey: &str, value_name: &str) -> ToolResult<Option<u32>> {
    let subkey = wide_null(subkey);
    let value_name = wide_null(value_name);
    let mut value = 0_u32;
    let mut byte_count = std::mem::size_of::<u32>() as u32;
    // SAFETY: names are NUL-terminated and the DWORD output buffer is valid.
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
            None,
            Some((&mut value as *mut u32).cast::<c_void>()),
            Some(&mut byte_count),
        )
    };
    if result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    result
        .ok()
        .map_err(|error| format!("cannot read TSF registry DWORD: {error}"))?;
    Ok(Some(value))
}

fn read_registry_string_hklm(subkey: &str, value_name: &str) -> ToolResult<Option<String>> {
    let subkey = wide_null(subkey);
    let value_name = wide_null(value_name);
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let mut byte_count = 0;
    // SAFETY: names are NUL-terminated and the output count is writable.
    let first = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            flags,
            None,
            None,
            Some(&mut byte_count),
        )
    };
    if first == ERROR_FILE_NOT_FOUND || first == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    first
        .ok()
        .map_err(|error| format!("cannot read TSF registry string size: {error}"))?;
    let mut wide = vec![0_u16; (byte_count as usize).div_ceil(2)];
    // SAFETY: the allocated UTF-16 buffer is at least byte_count bytes.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            flags,
            None,
            Some(wide.as_mut_ptr().cast::<c_void>()),
            Some(&mut byte_count),
        )
    }
    .ok()
    .map_err(|error| format!("cannot read TSF registry string: {error}"))?;
    while wide.last() == Some(&0) {
        wide.pop();
    }
    String::from_utf16(&wide)
        .map(Some)
        .map_err(|error| format!("TSF registry string is not UTF-16: {error}"))
}

fn set_category_registration(
    categories: &ITfCategoryMgr,
    category: &GUID,
    should_exist: bool,
) -> ToolResult<()> {
    let exists = category_exists(categories, category)?;
    let residue_exists = category_registry_residue_exists(category)?;
    if (should_exist && exists) || (!should_exist && !residue_exists) {
        return Ok(());
    }
    if should_exist {
        // SAFETY: COM is initialized and identifiers are stable for the call.
        unsafe { categories.RegisterCategory(&TIP_CLSID, category, &TIP_CLSID) }
            .map_err(|error| format!("category registration failed: {error}"))?;
        if !category_exists(categories, category)? {
            return Err("category registration did not persist both registry mappings".to_owned());
        }
    } else {
        // SAFETY: COM is initialized and identifiers are stable for the call.
        unsafe { categories.UnregisterCategory(&TIP_CLSID, category, &TIP_CLSID) }
            .map_err(|error| format!("category removal failed: {error}"))?;
        if category_registry_residue_exists(category)? {
            // Some Windows 11 builds return success while their CategoryMgr
            // cache retains the exact persistent mappings. Remove only this
            // TIP/category pair, leaving every other TIP and category intact.
            delete_exact_category_registration_residue(category).map_err(admin_hint)?;
        }
        if category_registry_residue_exists(category)? {
            return Err("category removal left persistent registry mappings".to_owned());
        }
    }
    Ok(())
}

fn category_exists(_categories: &ITfCategoryMgr, category: &GUID) -> ToolResult<bool> {
    let (category_path, item_path) = category_registry_paths(category);
    Ok(registry_key_exists_hklm(&category_path)? && registry_key_exists_hklm(&item_path)?)
}

fn category_registry_residue_exists(category: &GUID) -> ToolResult<bool> {
    let (category_path, item_path) = category_registry_paths(category);
    Ok(registry_key_exists_hklm(&category_path)? || registry_key_exists_hklm(&item_path)?)
}

fn category_registry_paths(category: &GUID) -> (String, String) {
    let tip = guid_text(&TIP_CLSID);
    let category = guid_text(category);
    (
        format!("SOFTWARE\\Microsoft\\CTF\\TIP\\{tip}\\Category\\Category\\{category}\\{tip}"),
        format!("SOFTWARE\\Microsoft\\CTF\\TIP\\{tip}\\Category\\Item\\{tip}\\{category}"),
    )
}

fn write_com_registration(dll: &Path) -> ToolResult<()> {
    let subkey = com_subkey();
    let subkey_wide = wide_null(&subkey);
    let mut key = HKEY::default();
    // SAFETY: all strings are NUL-terminated and output storage is valid.
    unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_wide.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE | KEY_WOW64_64KEY,
            None,
            &mut key,
            None,
        )
    }
    .ok()
    .map_err(|error| format!("cannot create COM registry key: {error}"))?;
    let key = RegistryKey(key);
    set_registry_string(key.0, None, &dll.as_os_str().to_string_lossy())?;
    set_registry_string(key.0, Some("ThreadingModel"), "Apartment")?;
    Ok(())
}

fn set_registry_string(key: HKEY, name: Option<&str>, value: &str) -> ToolResult<()> {
    let name_wide = name.map(wide_null);
    let name_ptr = name_wide
        .as_ref()
        .map_or_else(PCWSTR::null, |wide| PCWSTR(wide.as_ptr()));
    let bytes = wide_bytes_null(value);
    // SAFETY: value-name and byte slices remain valid for the duration of the call.
    unsafe { RegSetValueExW(key, name_ptr, None, REG_SZ, Some(&bytes)) }
        .ok()
        .map_err(|error| format!("cannot write COM registry value: {error}"))
}

fn read_com_registration() -> ToolResult<Option<String>> {
    let subkey = wide_null(&com_subkey());
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let mut byte_count = 0;
    // SAFETY: NUL-terminated subkey and output count are valid for the call.
    let first = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            PCWSTR::null(),
            flags,
            None,
            None,
            Some(&mut byte_count),
        )
    };
    if first == ERROR_FILE_NOT_FOUND || first == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    first
        .ok()
        .map_err(|error| format!("cannot read COM registry size: {error}"))?;
    let mut wide = vec![0_u16; (byte_count as usize).div_ceil(2)];
    // SAFETY: the allocated buffer is byte_count bytes or larger and remains valid.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            PCWSTR::null(),
            flags,
            None,
            Some(wide.as_mut_ptr().cast::<c_void>()),
            Some(&mut byte_count),
        )
    }
    .ok()
    .map_err(|error| format!("cannot read COM registry value: {error}"))?;
    let length = wide
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(wide.len());
    Ok(Some(String::from_utf16_lossy(&wide[..length])))
}

fn delete_com_registration() -> ToolResult<()> {
    let subkey = wide_null(&format!(
        "SOFTWARE\\Classes\\CLSID\\{}",
        guid_text(&TIP_CLSID)
    ));
    // SAFETY: the NUL-terminated target is the exact engineering CLSID subtree.
    let result = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(subkey.as_ptr())) };
    if result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND {
        return Ok(());
    }
    result
        .ok()
        .map_err(|error| format!("cannot remove COM registry tree: {error}"))
}

fn delete_category_registration_residue() -> ToolResult<()> {
    let subkey = wide_null(&format!(
        "SOFTWARE\\Microsoft\\CTF\\TIP\\{}\\Category",
        guid_text(&TIP_CLSID)
    ));
    // SAFETY: the NUL-terminated target is the exact engineering TIP category
    // subtree and is used only after supported TSF unregistration was verified
    // to have left the same four owned categories.
    let result = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(subkey.as_ptr())) };
    if result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND {
        return Ok(());
    }
    result
        .ok()
        .map_err(|error| format!("cannot remove TIP category registry residue: {error}"))
}

fn delete_exact_category_registration_residue(category: &GUID) -> ToolResult<()> {
    let (category_path, item_path) = category_registry_paths(category);
    for path in [category_path, item_path] {
        let subkey = wide_null(&path);
        // SAFETY: each NUL-terminated path names one exact mapping between
        // this engineering TIP CLSID and the requested category GUID.
        let result = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(subkey.as_ptr())) };
        if result != ERROR_FILE_NOT_FOUND && result != ERROR_PATH_NOT_FOUND {
            result.ok().map_err(|error| {
                format!("cannot remove exact category registry residue: {error}")
            })?;
        }
    }
    Ok(())
}

fn com_subkey() -> String {
    format!(
        "SOFTWARE\\Classes\\CLSID\\{}\\InprocServer32",
        guid_text(&TIP_CLSID)
    )
}

fn guid_text(guid: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7]
    )
}

fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_bytes_null(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn path_text_matches(value: &str, path: &Path) -> bool {
    value.eq_ignore_ascii_case(&path.as_os_str().to_string_lossy())
}

fn is_cargo_build_tree(path: &Path) -> bool {
    let components: Vec<String> = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    components
        .windows(2)
        .any(|pair| pair[0] == "target" && matches!(pair[1].as_str(), "debug" | "release"))
}

fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let value = path.as_os_str().to_string_lossy();
    if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    value
        .strip_prefix(r"\\?\")
        .map_or(path.clone(), PathBuf::from)
}

fn admin_hint(error: String) -> String {
    format!("{error}. Run this command from an elevated terminal (Administrator).")
}

fn json_string(value: Option<&str>) -> String {
    let Some(value) = value else {
        return "null".to_owned();
    };
    let mut result = String::with_capacity(value.len() + 2);
    result.push('"');
    for character in value.chars() {
        match character {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            character if character.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(result, "\\u{:04X}", character as u32);
            }
            character => result.push(character),
        }
    }
    result.push('"');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engineering_guid_formats_for_registry() {
        assert_eq!(
            guid_text(&TIP_CLSID),
            "{98CC7BDB-F291-488C-A132-845D403D5DF9}"
        );
    }

    #[test]
    fn pe_reader_rejects_truncation() {
        assert!(read_u32(&[0; 3], 0).is_err());
    }

    #[test]
    fn status_json_escapes_windows_paths() {
        assert_eq!(
            json_string(Some("C:\\Program Files\\CNIME-\"M0.1\"")),
            "\"C:\\\\Program Files\\\\CNIME-\\\"M0.1\\\"\""
        );
        assert_eq!(json_string(None), "null");
    }

    #[test]
    fn cargo_build_tree_is_never_a_registration_target() {
        assert!(is_cargo_build_tree(Path::new(
            r"C:\dev\cnime\target\release\ime_tip_windows.dll"
        )));
        assert!(!is_cargo_build_tree(Path::new(
            r"C:\Program Files\MaNongIme\versions\HASH\ime_tip_windows.dll"
        )));
    }

    #[test]
    fn disabled_profile_is_not_a_complete_installation() {
        let mut status = RegistrationStatus {
            com_path: Some(r"C:\Program Files\MaNongIme\ime_tip_windows.dll".to_owned()),
            profile: true,
            profile_description: Some(ENGINEERING_DISPLAY_NAME.to_owned()),
            profile_icon_file: Some(r"C:\Program Files\MaNongIme\ime_tip_windows.dll".to_owned()),
            profile_icon_index: Some(PRODUCT_ICON_RESOURCE_INDEX),
            profile_default_enabled: true,
            profile_enabled: false,
            keyboard_category: true,
            display_attribute_category: true,
            ui_element_category: true,
            immersive_category: true,
        };
        assert!(!status.complete());
        status.profile_enabled = true;
        assert!(status.complete());
        status.ui_element_category = false;
        assert!(!status.complete());
        status.ui_element_category = true;
        status.immersive_category = false;
        assert!(!status.complete());
    }
}
