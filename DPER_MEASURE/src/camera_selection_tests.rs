//! DPM-84 / LLT-ACQ-001-01.
use super::*;
use crate::camera::CameraInput;
use nokhwa::utils::{CameraFormat, CameraIndex, FrameFormat};

#[test]
fn hdmi_source_selects_only_compatible_devices_after_refresh() {
    let mut app = DperMeasureApp::new_with_services(egui::Context::default(), false);
    app.camera_source_kind = Some(camera::SourceKind::Camera);
    app.cameras = vec![
        (CameraInput::AndroidUsb("phone".into()), "Smartphone Android (USB)".into(), "adb-usb:phone".into()),
        (CameraInput::Native(CameraIndex::Index(0)), "Logitech Webcam".into(), "webcam".into()),
    ];
    app.select_camera_after_refresh(Some("adb-usb:phone"), false);
    assert!(app.cameras.get(app.selected_camera).is_none());
    assert!(!app.camera_matches_source_kind("Logitech Webcam", "webcam"));

    app.cameras.push((
        CameraInput::Native(CameraIndex::Index(1)),
        "USB Video".into(),
        "hdmi".into(),
    ));
    app.select_camera_after_refresh(None, false);
    assert_eq!(app.cameras[app.selected_camera].2, "hdmi");

    app.camera_source_kind = Some(camera::SourceKind::Smartphone);
    app.select_camera_after_refresh(Some("hdmi"), false);
    assert_eq!(app.cameras[app.selected_camera].2, "adb-usb:phone");
}

#[test]
fn homonymous_camera_rejection_preserves_the_active_capture() {
    let ctx = egui::Context::default();
    let mut app = DperMeasureApp::new_with_services(ctx.clone(), false);
    let active_mode = CameraFormat::new_from(1920, 1080, FrameFormat::MJPEG, 30);
    let requested = CameraFormat::new_from(1280, 720, FrameFormat::YUYV, 15);
    app.cameras = vec![
        (CameraInput::Native(CameraIndex::Index(0)), "Microscope".into(), "uvc-a".into()),
        (CameraInput::Native(CameraIndex::Index(1)), "Microscope".into(), "uvc-b".into()),
    ];
    app.active_device = "Microscope".into();
    app.active_device_id = "uvc-a".into();
    app.camera_frame_rate = 30;
    app.image = Some(ImageData { width: 1, height: 1, rgb: vec![17, 18, 19], source: "uvc-a".into() });
    app.camera_modes_camera = Some("uvc-b".into());
    app.camera_modes = vec![camera::CameraMode { format: requested, label: "requested".into() }];
    app.selected_camera_mode = Some(0);
    app.running = true;
    let (active, _active_sender) = camera::simulated_open();
    app.camera_task = Some(active);
    let before = (app.capture_id.clone(), app.document_revision);
    let (candidate, sender) = camera::simulated_open();
    app.start_camera_with(1, |index, id, mode, previous| {
        assert_eq!(index, CameraInput::Native(CameraIndex::Index(1)));
        assert_eq!(id, "uvc-b");
        assert_eq!(mode, Some(requested));
        assert!(previous.is_none());
        candidate
    }).unwrap();
    assert_eq!(app.active_device_id, "uvc-a");
    let rejection = camera::select_format(&[active_mode], Some(requested)).unwrap_err();
    sender.send(CameraMessage::Error(rejection.clone())).unwrap();
    app.poll_camera_open(&ctx);
    assert!(app.pending_camera.is_none());
    assert!(app.running && app.camera_task.is_some());
    assert_eq!(app.active_device_id, "uvc-a");
    assert_eq!(app.camera_frame_rate, 30);
    assert_eq!((app.capture_id.clone(), app.document_revision), before);
    assert_eq!(app.image.as_ref().unwrap().rgb, [17, 18, 19]);
    assert!(app.message.contains(&rejection));

    let (candidate, sender) = camera::simulated_open();
    app.start_camera_with(1, |_, _, _, _| candidate).unwrap();
    sender.send(CameraMessage::Opened {
        format: requested,
        modes: vec![camera::CameraMode { format: requested, label: "requested".into() }],
    }).unwrap();
    app.poll_camera_open(&ctx);
    assert_eq!(app.active_device_id, "uvc-b");
    assert_eq!(app.camera_modes_camera.as_deref(), Some("uvc-b"));
    assert_eq!(app.camera_modes[app.selected_camera_mode.unwrap()].format, requested);
    assert_eq!(app.camera_frame_rate, 15);
    assert_ne!(app.capture_id, before.0);
}

#[test]
fn switching_to_usb_releases_the_linked_phone_camera_and_keeps_its_last_image_until_open() {
    let ctx = egui::Context::default();
    let mut app = DperMeasureApp::new_with_services(ctx.clone(), false);
    app.active_device = "Xiaomi 13T (Windows Virtual Camera)".into();
    app.active_device_id = "windows-camera".into();
    app.running = true;
    app.image = Some(ImageData {
        width: 1, height: 1, rgb: vec![17, 18, 19], source: "Flux caméra".into(),
    });
    app.camera_task = Some(camera::simulated_open().0);
    app.cameras = vec![(
        CameraInput::AndroidUsb("usb-phone".into()),
        "Smartphone Android (USB)".into(),
        format!("{}usb-phone", camera::ANDROID_USB_ID_PREFIX),
    )];

    let (candidate, sender) = camera::simulated_open();
    app.start_camera_with(0, |input, _, _, previous| {
        assert_eq!(input, CameraInput::AndroidUsb("usb-phone".into()));
        assert!(previous.is_some());
        candidate
    }).unwrap();
    assert!(app.paused && !app.running);
    sender.send(CameraMessage::Error("Flux USB indisponible".into())).unwrap();
    app.poll_camera_open(&ctx);
    assert!(app.pending_camera.is_none());
    assert_eq!(app.active_device_id, "windows-camera");
    assert_eq!(app.image.as_ref().unwrap().rgb, [17, 18, 19]);
}
