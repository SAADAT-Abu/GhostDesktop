//! @author kongweiguang

use ghostdesk_application::ports::system::DisplayModeDescriptor;
use ghostdesk_domain::{
    DxgiRawOutputMeta, MS_BASIC_RENDER_DEVICE_ID, MS_BASIC_RENDER_VENDOR_ID,
    select_two_pass_dxgi_device_names,
};
use ghostdesk_infrastructure::{
    DisplayAdapterInfo, DisplayModeCandidate, VirtualDisplayDriverKind, classify_virtual_driver,
    filter_and_sort_display_modes, probe_from_adapters, rank_usable_virtual_adapters,
    recommended_dpi_for_resolution,
};

#[test]
fn filter_and_sort_display_modes_sorts_strictly_by_width_height_refresh_descending() {
    let candidates = vec![
        DisplayModeCandidate {
            width: 640,
            height: 480,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2240,
            height: 1400,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1080,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 1856,
            height: 1392,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2048,
            height: 1152,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1440,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1440,
            refresh_hz: 144,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1440,
            refresh_hz: 144,
            bits_per_pel: 16,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1600,
            refresh_hz: 120,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 1920,
            height: 1200,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
    ];

    let sorted = filter_and_sort_display_modes(&candidates);
    assert_eq!(
        sorted,
        vec![
            DisplayModeDescriptor {
                width: 2560,
                height: 1600,
                refresh_hz: 120,
            },
            DisplayModeDescriptor {
                width: 2560,
                height: 1440,
                refresh_hz: 144,
            },
            DisplayModeDescriptor {
                width: 2560,
                height: 1440,
                refresh_hz: 60,
            },
            DisplayModeDescriptor {
                width: 2560,
                height: 1080,
                refresh_hz: 60,
            },
            DisplayModeDescriptor {
                width: 2240,
                height: 1400,
                refresh_hz: 60,
            },
            DisplayModeDescriptor {
                width: 2048,
                height: 1152,
                refresh_hz: 60,
            },
            DisplayModeDescriptor {
                width: 1920,
                height: 1200,
                refresh_hz: 60,
            },
            DisplayModeDescriptor {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
            },
            DisplayModeDescriptor {
                width: 1856,
                height: 1392,
                refresh_hz: 60,
            },
        ]
    );

    for pair in sorted.windows(2) {
        assert!(
            pair[0].width >= pair[1].width,
            "resolution list widths must be monotonically non-increasing, found inversion: {:?} -> {:?}",
            pair[0],
            pair[1]
        );
        if pair[0].width == pair[1].width {
            assert!(
                pair[0].height >= pair[1].height,
                "heights for equal width must be monotonically non-increasing, found inversion: {:?} -> {:?}",
                pair[0],
                pair[1]
            );
        }
    }
}

#[test]
fn infrastructure_reexports_domain_classifier_and_excludes_physical_short_token_ids() {
    let domain_kind =
        ghostdesk_domain::classify_virtual_driver("MttVDD Virtual Display", "ROOT\\MTTVDD\\0000");
    let infra_kind = classify_virtual_driver("MttVDD Virtual Display", "ROOT\\MTTVDD\\0000");
    assert_eq!(domain_kind, infra_kind);
    assert_eq!(
        infra_kind,
        Some(VirtualDisplayDriverKind::IddSampleOrMttVdd)
    );

    let adapters = vec![
        DisplayAdapterInfo {
            device_name: "\\\\.\\DISPLAY1".to_owned(),
            device_string: "Intel(R) Iris(R) Xe Graphics".to_owned(),
            device_id: "PCI\\VEN_8086&DEV_A7A0&SUBSYS_4&1a2b3idd&0&sdd_mtt_vdd".to_owned(),
            active: true,
            primary: true,
            mirroring_driver: false,
            detected_virtual_driver: None,
        },
        DisplayAdapterInfo {
            device_name: "\\\\.\\DISPLAY2".to_owned(),
            device_string: "SudoVDA Virtual Display Adapter".to_owned(),
            device_id: "ROOT\\SUDOVDA\\0000".to_owned(),
            active: true,
            primary: false,
            mirroring_driver: false,
            detected_virtual_driver: None,
        },
    ];

    let report = probe_from_adapters(&adapters);
    assert_eq!(
        report.virtual_drivers,
        vec![VirtualDisplayDriverKind::SudoVda]
    );

    let ranked = rank_usable_virtual_adapters(&adapters, |a| a.active);
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].1.device_name, "\\\\.\\DISPLAY2");
}

#[test]
fn two_pass_dxgi_enumeration_aligns_software_iddcx_display_id_and_preserves_vm_fallback() {
    let hybrid_host = vec![
        DxgiRawOutputMeta {
            device_name: "\\\\.\\DISPLAY4".to_owned(),
            vendor_id: MS_BASIC_RENDER_VENDOR_ID,
            device_id: MS_BASIC_RENDER_DEVICE_ID,
            adapter_flags: 2,
            adapter_desc: "Microsoft Basic Render Driver".to_owned(),
            is_software_adapter: true,
            is_virtual_output: true,
        },
        DxgiRawOutputMeta {
            device_name: "\\\\.\\DISPLAY1".to_owned(),
            vendor_id: 0x10DE,
            device_id: 0x28E0,
            adapter_flags: 0,
            adapter_desc: "NVIDIA GeForce RTX 4060 Laptop GPU".to_owned(),
            is_software_adapter: false,
            is_virtual_output: false,
        },
        DxgiRawOutputMeta {
            device_name: "\\\\.\\display1".to_owned(),
            vendor_id: MS_BASIC_RENDER_VENDOR_ID,
            device_id: MS_BASIC_RENDER_DEVICE_ID,
            adapter_flags: 2,
            adapter_desc: "Microsoft Basic Render Driver".to_owned(),
            is_software_adapter: true,
            is_virtual_output: false,
        },
        DxgiRawOutputMeta {
            device_name: "\\\\.\\DISPLAY8".to_owned(),
            vendor_id: MS_BASIC_RENDER_VENDOR_ID,
            device_id: MS_BASIC_RENDER_DEVICE_ID,
            adapter_flags: 2,
            adapter_desc: "Microsoft Basic Render Driver".to_owned(),
            is_software_adapter: true,
            is_virtual_output: false,
        },
    ];

    assert_eq!(
        select_two_pass_dxgi_device_names(&hybrid_host),
        vec!["\\\\.\\DISPLAY1".to_owned(), "\\\\.\\DISPLAY4".to_owned()]
    );

    let vm_only_basic = vec![DxgiRawOutputMeta {
        device_name: "\\\\.\\DISPLAY1".to_owned(),
        vendor_id: MS_BASIC_RENDER_VENDOR_ID,
        device_id: MS_BASIC_RENDER_DEVICE_ID,
        adapter_flags: 2,
        adapter_desc: "Microsoft Basic Render Driver".to_owned(),
        is_software_adapter: true,
        is_virtual_output: false,
    }];
    assert_eq!(
        select_two_pass_dxgi_device_names(&vm_only_basic),
        vec!["\\\\.\\DISPLAY1".to_owned()]
    );
}

#[test]
fn portrait_display_modes_survive_filter_and_receive_symmetric_dpi_recommendations() {
    let raw = vec![
        DisplayModeCandidate {
            width: 720,
            height: 1280,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 1440,
            height: 2560,
            refresh_hz: 144,
            bits_per_pel: 32,
        },
        DisplayModeCandidate {
            width: 480,
            height: 640,
            refresh_hz: 60,
            bits_per_pel: 32,
        },
    ];
    let sorted = filter_and_sort_display_modes(&raw);
    let pairs: Vec<(u32, u32)> = sorted.iter().map(|m| (m.width, m.height)).collect();
    assert_eq!(
        pairs,
        vec![(1440, 2560), (720, 1280)],
        "portrait 720x1280 and 1440x2560 should be kept, while 480x640 below 800x600 should be filtered"
    );

    assert_eq!(recommended_dpi_for_resolution(1440, 2560), 100);
    assert_eq!(recommended_dpi_for_resolution(2160, 3840), 150);
    assert_eq!(recommended_dpi_for_resolution(2880, 5120), 200);
}

#[cfg(windows)]
#[test]
fn windows_live_display_modes_follow_width_height_descending_order() {
    if let Ok(modes) = ghostdesk_infrastructure::list_windows_display_modes(0) {
        for pair in modes.windows(2) {
            assert!(
                (pair[0].width, pair[0].height, pair[0].refresh_hz)
                    >= (pair[1].width, pair[1].height, pair[1].refresh_hz),
                "enumerated physical display modes must be strictly sorted descending by (width, height, refresh_hz): {:?} -> {:?}",
                pair[0],
                pair[1]
            );
        }
    }
}
