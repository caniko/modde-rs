/// Current output signal, not the monitor's advertised EDID capabilities.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HdrOutput {
    Active,
    Sdr,
    Unknown,
}

impl HdrOutput {
    /// A game can open on any enabled display. Require agreement across outputs.
    #[must_use]
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            linux::probe().unwrap_or(Self::Unknown)
        }
        #[cfg(not(target_os = "linux"))]
        Self::Unknown
    }

    #[cfg(any(target_os = "linux", test))]
    fn combine(self, other: Self) -> Self {
        if self == other { self } else { Self::Unknown }
    }

    #[cfg(any(target_os = "linux", test))]
    fn metadata(blob: &[u8]) -> Self {
        // Linux drm_mode.h: hdr_output_metadata starts with a u32 metadata type,
        // then hdr_metadata_infoframe.eotf (CTA-861: 2 = PQ, 3 = HLG).
        match blob {
            [0, 0, 0, 0, 2 | 3, ..] if blob.len() >= 30 => Self::Active,
            [0, 0, 0, 0, 0, ..] if blob.len() >= 30 => Self::Sdr,
            _ => Self::Unknown,
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::{self, File};
    use std::os::fd::{AsFd, BorrowedFd};
    use std::path::Path;

    use drm::control::{Device as _, connector};
    use drm::{ClientCapability, Device as _};

    use super::HdrOutput;

    struct Card(File);

    impl AsFd for Card {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl drm::Device for Card {}
    impl drm::control::Device for Card {}

    // Only read properties. Atomic capability exposes the per-connector state
    // on this descriptor; it doesn't commit a mode change or require DRM master.
    fn signal(card: &str, path: &Path) -> Option<HdrOutput> {
        let id = fs::read_to_string(path.join("connector_id")).ok()?;
        let connector = connector::Handle::from(id.trim().parse::<std::num::NonZeroU32>().ok()?);
        let device = Card(File::open(Path::new("/dev/dri").join(card)).ok()?);
        device
            .set_client_capability(ClientCapability::Atomic, true)
            .ok()?;
        let props = device.get_properties(connector).ok()?;
        for (property, value) in props.iter() {
            let info = device.get_property(*property).ok()?;
            if info.name().to_bytes() == b"HDR_OUTPUT_METADATA" {
                return Some(if *value == 0 {
                    HdrOutput::Sdr
                } else {
                    HdrOutput::metadata(&device.get_property_blob(*value).ok()?)
                });
            }
        }
        None
    }

    pub(super) fn probe() -> Option<HdrOutput> {
        let mut result: Option<HdrOutput> = None;
        for entry in fs::read_dir("/sys/class/drm").ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let Some((card, _)) = name.to_str()?.split_once('-') else {
                continue;
            };
            if !card.starts_with("card") {
                continue;
            }
            let path = entry.path();
            match fs::read_to_string(path.join("enabled")).ok()?.trim() {
                "disabled" => continue,
                "enabled" => (),
                _ => return None,
            }
            let current = signal(card, &path)?;
            result = Some(result.map_or(current, |prior| prior.combine(current)));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::HdrOutput::{self, Active, Sdr, Unknown};

    #[test]
    fn only_valid_hdr_signals_on_every_output_select_hdr() {
        let mut blob = [0; 32];
        assert_eq!(HdrOutput::metadata(&blob), Sdr);
        for eotf in [2, 3] {
            blob[4] = eotf;
            assert_eq!(HdrOutput::metadata(&blob), Active);
        }
        assert_eq!(HdrOutput::metadata(&blob[..5]), Unknown);
        blob[0] = 1;
        assert_eq!(HdrOutput::metadata(&blob), Unknown);
        assert_eq!(Active.combine(Active), Active);
        assert_eq!(Active.combine(Sdr), Unknown);
        assert_eq!(Unknown.combine(Active), Unknown);
    }
}
