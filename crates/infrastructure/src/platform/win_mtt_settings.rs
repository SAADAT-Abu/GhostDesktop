//! @author kongweiguang

use std::{fs, io::ErrorKind, path::Path};

use crate::{
    error::InfraError,
    platform::win_idd_mtt::MttVddOpError,
    storage::atomic::{atomic_write_file, ensure_regular_or_missing},
};

use super::win_mtt_xml::ensure_xml_within_limit;
pub use super::win_mtt_xml::{
    MTT_VDD_MAX_XML_BYTES, MTT_VDD_RECOVERY_MAX_BYTES, ensure_mtt_vdd_default_resolution_head,
    parse_mtt_vdd_settings_count, patch_mtt_vdd_settings_xml, patch_mtt_vdd_settings_xml_with_mode,
};

pub fn is_mtt_path_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn validate_mtt_parent_and_target(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<fs::Metadata>, InfraError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            InfraError::invalid_input("path", "The MttVDD config path has no parent directory")
        })?;
    match fs::symlink_metadata(parent) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(InfraError::storage_io(
                "Checking the MttVDD config directory",
                err,
            ));
        }
        Ok(meta) if !meta.is_dir() || is_mtt_path_reparse_point(&meta) => {
            return Err(InfraError::invalid_input(
                "path",
                "The MttVDD config directory is a symbolic link or reparse point; access refused",
            ));
        }
        Ok(_) => {}
    }
    ensure_regular_or_missing(path)?;
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(InfraError::storage_io(
            "Checking the MttVDD config file",
            err,
        )),
        Ok(meta) if is_mtt_path_reparse_point(&meta) || !meta.is_file() => {
            Err(InfraError::invalid_input(
                "path",
                "The MttVDD config file is a symbolic link, reparse point or irregular file; access refused",
            ))
        }
        Ok(meta) if meta.len() > max_bytes => Err(InfraError::invalid_input(
            "path",
            format!(
                "The MttVDD config file exceeds the size limit ({} bytes)",
                max_bytes
            ),
        )),
        Ok(meta) => Ok(Some(meta)),
    }
}

pub fn validate_mtt_vdd_settings_path(path: &Path) -> Result<(), InfraError> {
    validate_mtt_parent_and_target(path, MTT_VDD_MAX_XML_BYTES).map(|_| ())
}

pub fn validate_mtt_vdd_recovery_path(path: &Path) -> Result<(), InfraError> {
    validate_mtt_parent_and_target(path, MTT_VDD_RECOVERY_MAX_BYTES).map(|_| ())
}

pub fn read_mtt_vdd_settings_xml(path: &Path) -> Result<Option<String>, InfraError> {
    let meta = validate_mtt_parent_and_target(path, MTT_VDD_MAX_XML_BYTES)?;
    if meta.is_none() {
        return Ok(None);
    }
    let bytes = fs::read(path)
        .map_err(|err| InfraError::storage_io("Reading the MttVDD config file", err))?;
    if bytes.len() as u64 > MTT_VDD_MAX_XML_BYTES {
        return Err(InfraError::invalid_input(
            "path",
            "The MttVDD config file exceeds the 1 MiB limit",
        ));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|err| InfraError::CorruptConfiguration {
            path: path.display().to_string(),
            reason: format!("The MttVDD config file is not valid UTF-8: {err}"),
        })
}

pub fn read_mtt_recovery_json(path: &Path) -> Result<Option<String>, InfraError> {
    let meta = validate_mtt_parent_and_target(path, MTT_VDD_RECOVERY_MAX_BYTES)?;
    if meta.is_none() {
        return Ok(None);
    }
    let bytes = fs::read(path)
        .map_err(|err| InfraError::storage_io("Reading the MttVDD recovery journal", err))?;
    if bytes.len() as u64 > MTT_VDD_RECOVERY_MAX_BYTES {
        return Err(InfraError::invalid_input(
            "path",
            format!(
                "The MttVDD recovery journal exceeds the {}-byte limit",
                MTT_VDD_RECOVERY_MAX_BYTES
            ),
        ));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|err| InfraError::CorruptConfiguration {
            path: path.display().to_string(),
            reason: format!("The MttVDD recovery journal is not valid UTF-8: {err}"),
        })
}

pub fn atomic_write_mtt_vdd_settings_xml(path: &Path, xml: &str) -> Result<(), MttVddOpError> {
    let write_result = (|| -> Result<(), InfraError> {
        ensure_xml_within_limit(xml)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
            && !parent.exists()
        {
            fs::create_dir_all(parent).map_err(|err| {
                InfraError::storage_io("Creating the MttVDD config directory", err)
            })?;
        }
        validate_mtt_parent_and_target(path, MTT_VDD_MAX_XML_BYTES)?;
        atomic_write_file(path, xml.as_bytes())
    })();
    write_result.map_err(|err| map_mtt_settings_io_error(path, err))
}

pub fn map_mtt_settings_io_error(path: &Path, err: InfraError) -> MttVddOpError {
    match err {
        InfraError::StorageIo { ref source, .. }
            if source.kind() == ErrorKind::PermissionDenied || source.raw_os_error() == Some(5) =>
        {
            MttVddOpError::ElevationRequired(format!(
                "Writing MttVDD config file {} was denied access (ERROR_ACCESS_DENIED). Run as administrator or start the GhostDesk system service",
                path.display()
            ))
        }
        other => MttVddOpError::IoFailure(format!(
            "Reading or writing MttVDD config file {} failed: {other}",
            path.display()
        )),
    }
}

pub fn mtt_vdd_config_is_ready(xml_path: &Path) -> bool {
    let Some(parent) = xml_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return false;
    };
    let Ok(meta) = fs::symlink_metadata(parent) else {
        return false;
    };
    if !meta.is_dir() || is_mtt_path_reparse_point(&meta) {
        return false;
    }
    if validate_mtt_parent_and_target(xml_path, MTT_VDD_MAX_XML_BYTES).is_err() {
        return false;
    }
    let xml_valid = match read_mtt_vdd_settings_xml(xml_path) {
        Ok(None) => true,
        Ok(Some(xml)) => parse_mtt_vdd_settings_count(&xml).is_ok(),
        Err(_) => false,
    };
    if !xml_valid {
        return false;
    }
    let probe = parent.join(format!(".ghostdesk-mtt-ready-{}.tmp", uuid::Uuid::new_v4()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub fn initialize_mtt_vdd_settings_idle(
    xml_path: &Path,
    template_path: Option<&Path>,
    gpu: Option<&crate::platform::win_idd_mtt::HardwareEncodeGpuBinding>,
) -> Result<(), MttVddOpError> {
    if validate_mtt_parent_and_target(xml_path, MTT_VDD_MAX_XML_BYTES)
        .map(|meta| meta.is_some())
        .map_err(|err| map_mtt_settings_io_error(xml_path, err))?
    {
        return Ok(());
    }
    let prepared = (|| -> Result<String, InfraError> {
        if let Some(template) = template_path
            && let Some(raw) = read_mtt_vdd_settings_xml(template)?
        {
            return patch_mtt_vdd_settings_xml(&raw, 0);
        }
        let rendered = crate::platform::win_idd_mtt::render_mtt_vdd_settings_xml(0, gpu, None);
        patch_mtt_vdd_settings_xml(&rendered, 0)
    })()
    .map_err(|err| map_mtt_settings_io_error(xml_path, err))?;
    atomic_write_mtt_vdd_settings_xml(xml_path, &prepared)
}
