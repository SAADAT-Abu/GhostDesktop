//! @author kongweiguang

use std::collections::HashMap;

pub fn device_name_from_token(token: &str) -> Option<&str> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(dev) = trimmed
        .split(';')
        .find_map(|s| s.trim().strip_prefix("device=").map(str::trim))
    {
        return (!dev.is_empty()).then_some(dev);
    }
    (!trimmed.starts_with("slot=")).then_some(trimmed)
}

pub fn slot_from_token(token: &str) -> Option<u8> {
    token
        .trim()
        .split(';')
        .find_map(|s| s.trim().strip_prefix("slot=")?.trim().parse::<u8>().ok())
}

pub type DeviceSettingEntry<T> = (String, T);

pub type DisplayRestoreSnapshot<R, D> = (Vec<DeviceSettingEntry<R>>, Vec<DeviceSettingEntry<D>>);

#[derive(Clone, Debug)]
pub struct DisplayRestoreTracker<R, D> {
    resolutions: HashMap<String, R>,
    dpi_scales: HashMap<String, D>,
}

impl<R, D> Default for DisplayRestoreTracker<R, D> {
    fn default() -> Self {
        Self {
            resolutions: HashMap::new(),
            dpi_scales: HashMap::new(),
        }
    }
}

fn clone_setting_entries<V: Clone>(map: &HashMap<String, V>) -> Vec<DeviceSettingEntry<V>> {
    map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

impl<R, D> DisplayRestoreTracker<R, D> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_resolution_if_absent(&mut self, device_name: String, original: R) {
        self.resolutions.entry(device_name).or_insert(original);
    }

    pub fn record_dpi_scale_if_absent(&mut self, device_name: String, original: D) {
        self.dpi_scales.entry(device_name).or_insert(original);
    }

    pub fn apply_and_record_resolution<E>(
        &mut self,
        dev: &str,
        orig: R,
        apply: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        apply()?;
        self.record_resolution_if_absent(dev.to_owned(), orig);
        Ok(())
    }

    pub fn apply_and_record_dpi_scale<E>(
        &mut self,
        dev: &str,
        orig: D,
        apply: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        apply()?;
        self.record_dpi_scale_if_absent(dev.to_owned(), orig);
        Ok(())
    }

    pub fn snapshot_entries(&self) -> DisplayRestoreSnapshot<R, D>
    where
        R: Clone,
        D: Clone,
    {
        (
            clone_setting_entries(&self.resolutions),
            clone_setting_entries(&self.dpi_scales),
        )
    }

    pub fn remove_restored(&mut self, restored_res: &[String], restored_dpi: &[String]) {
        for d in restored_res {
            self.resolutions.remove(d);
        }
        for d in restored_dpi {
            self.dpi_scales.remove(d);
        }
    }

    pub fn restore_with(
        &mut self,
        mut restore_res: impl FnMut(&str, &R) -> Result<(), String>,
        mut restore_dpi: impl FnMut(&str, &D) -> Result<(), String>,
    ) -> Vec<String>
    where
        R: Clone,
        D: Clone,
    {
        let (resolutions, dpi_scales) = self.snapshot_entries();
        let (mut ok_res, mut ok_dpi, mut failures) = (Vec::new(), Vec::new(), Vec::new());
        for (dev, saved) in resolutions {
            restore_res(&dev, &saved).map_or_else(|e| failures.push(e), |()| ok_res.push(dev));
        }
        for (dev, saved) in dpi_scales {
            restore_dpi(&dev, &saved).map_or_else(|e| failures.push(e), |()| ok_dpi.push(dev));
        }
        self.remove_restored(&ok_res, &ok_dpi);
        failures
    }

    pub fn resolution(&self, device_name: &str) -> Option<&R> {
        self.resolutions.get(device_name)
    }

    pub fn dpi_scale(&self, device_name: &str) -> Option<&D> {
        self.dpi_scales.get(device_name)
    }

    pub fn is_empty(&self) -> bool {
        self.resolutions.is_empty() && self.dpi_scales.is_empty()
    }
}
