//! Windows catalog and Shell icon regression tests. @author kongweiguang

#![cfg(all(windows, feature = "desktop"))]

use ghostdesk_application::ports::system::{
    HostPowerControlPort, InstalledAppDescriptor, stable_app_id,
};
use ghostdesk_infrastructure::{
    SystemControlAdapter, WinRunningSnapshot, build_windows_v2_entries,
    win_apps::lnk::parse_lnk_target_path,
};
use windows::Win32::{
    Globalization::GetACP,
    System::Threading::{GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources},
};

#[test]
fn ansi_shortcut_uses_system_code_page() {
    let (bytes, expected): (&[u8], &str) = match unsafe { GetACP() } {
        936 => (b"C:\\caf\xa8\xa6.exe\0", r"C:\café.exe"),
        1252 => (b"C:\\caf\xe9.exe\0", r"C:\café.exe"),
        65001 => ("C:\\café.exe\0".as_bytes(), r"C:\café.exe"),
        _ => (b"C:\\test.exe\0", r"C:\test.exe"),
    };
    let mut link = vec![0; 0x4c + 0x1c];
    link[0] = 0x4c;
    link[0x14] = 2;
    link[0x4c] = (0x1c + bytes.len()) as u8;
    link[0x50] = 0x1c;
    link[0x54] = 1;
    link[0x5c] = 0x1c;
    link.extend_from_slice(bytes);
    assert_eq!(parse_lnk_target_path(&link).as_deref(), Some(expected));
}

#[test]
fn catalog_identity_is_independent_of_resolution_and_case() {
    let apps = build_windows_v2_entries(
        vec![InstalledAppDescriptor {
            name: "Café".into(),
            executable_path: r"\\?\C:\Menu\App.lnk".into(),
            icon_key: None,
        }],
        &|_| Some(r"D:\v2\Editor.exe".into()),
        &WinRunningSnapshot::default(),
    );
    assert_eq!(apps[0].app_id, stable_app_id(" c:/Menu/app.LNK "));
    assert_ne!(apps[0].app_id, stable_app_id("d:/Menu/app.LNK"));
}

fn handles() -> (u32, u32) {
    unsafe {
        (
            GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS),
            GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS),
        )
    }
}

#[test]
fn real_shell_icon_has_alpha_and_releases_handles() -> Result<(), Box<dyn std::error::Error>> {
    let adapter = SystemControlAdapter::system();
    let path = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join("notepad.exe");
    let png = adapter
        .extract_app_icon_png(&path.to_string_lossy())?
        .ok_or("no system icon")?;
    assert!(png.len() <= 32 * 1024);
    let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.to_rgba8();
    assert_eq!(image.dimensions(), (32, 32));
    assert!(image.pixels().any(|pixel| pixel[3] > 0));
    assert!(image.pixels().any(|pixel| pixel[3] < 255));
    assert_eq!(
        adapter.extract_app_icon_png(&path.to_string_lossy().to_uppercase())?,
        Some(png)
    );
    let temp = tempfile::tempdir()?;
    let before = handles();
    for index in 0..16 {
        let copy = temp.path().join(format!("app-{index}.exe"));
        std::fs::copy(&path, &copy)?;
        assert!(
            adapter
                .extract_app_icon_png(&copy.to_string_lossy())?
                .is_some()
        );
    }
    let after = handles();
    assert!(
        after.0 <= before.0 + 2 && after.1 <= before.1 + 2,
        "{before:?} -> {after:?}"
    );
    Ok(())
}
