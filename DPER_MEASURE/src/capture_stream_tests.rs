//! DPM-88 / LLT-ACQ-002-01.
use super::*;

fn frame(marker: u8) -> camera::Frame {
    let (width, height) = (96, 64);
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height {
        for x in 0..width {
            let value = if (x / 8 + y / 8) % 2 == 0 { 64 } else { 192 };
            rgb.extend_from_slice(&[value, value, value]);
        }
    }
    rgb[0] = marker;
    camera::Frame {
        width, height, frame_rate: 30, rgb, captured_at: SystemTime::now(), received_at: Instant::now(),
    }
}

fn streaming_app(ctx: &egui::Context) -> DperMeasureApp {
    let mut app = DperMeasureApp::new_with_services(ctx.clone(), false);
    let (task, _) = camera::simulated_open();
    app.camera_task = Some(task);
    app.running = true;
    app.paused = false;
    app.image_is_imported = false;
    app.edge_snap_enabled = false;
    app
}

#[test]
fn lumix_original_becomes_a_new_frozen_capture_and_preserves_the_jpeg() {
    let ctx = egui::Context::default();
    let mut app = streaming_app(&ctx);
    let (task, commands) = camera::simulated_lumix();
    app.camera_task = Some(task);
    app.active_device = "Lumix DC-S5M2 (USB)".into();
    app.active_device_id = format!("{}test", camera::LUMIX_USB_ID_PREFIX);
    app.camera_task.as_ref().unwrap().publish_test_frame(frame(42));
    app.poll_camera(&ctx);
    let preview_id = app.capture_id.clone();
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("lumix.jpg");
    let source = image::RgbImage::from_pixel(256, 160, image::Rgb([60, 100, 140]));
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode_image(&source).unwrap();
    let decoded = image::load_from_memory(&jpeg).unwrap().into_rgb8();

    app.queue_lumix_photo(destination.clone(), false).unwrap();
    let reply = commands.try_recv().unwrap();
    reply.send(Ok(camera::StillPhoto { jpeg: jpeg.clone(), image: decoded.clone() })).ok().unwrap();
    app.poll_lumix_photo(&ctx);

    assert_eq!(fs::read(destination).unwrap(), jpeg);
    let image = app.image.as_ref().unwrap();
    assert_eq!([image.width, image.height], [256, 160]);
    assert_eq!(&image.rgb, decoded.as_raw());
    assert!(app.running && app.paused);
    assert_ne!(app.capture_id, preview_id);
    assert!(app.mm_per_pixel.is_none());
    app.camera_task.as_ref().unwrap().publish_test_frame(frame(43));
    app.poll_camera(&ctx);
    assert_eq!(&app.image.as_ref().unwrap().rgb, decoded.as_raw());
}

#[test]
fn lumix_photo_arriving_after_an_edit_saves_the_file_without_replacing_the_capture() {
    let ctx = egui::Context::default();
    let mut app = streaming_app(&ctx);
    let (task, commands) = camera::simulated_lumix();
    app.camera_task = Some(task);
    app.camera_task.as_ref().unwrap().publish_test_frame(frame(42));
    app.poll_camera(&ctx);
    let preview_id = app.capture_id.clone();
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("lumix.jpg");
    let image = image::RgbImage::new(256, 160);
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode_image(&image).unwrap();

    app.queue_lumix_photo(destination.clone(), false).unwrap();
    app.document_revision = app.document_revision.wrapping_add(1);
    let reply = commands.try_recv().unwrap();
    reply.send(Ok(camera::StillPhoto { jpeg: jpeg.clone(), image })).ok().unwrap();
    app.poll_lumix_photo(&ctx);

    assert_eq!(fs::read(destination).unwrap(), jpeg);
    assert_eq!(app.capture_id, preview_id);
    assert_eq!(app.image.as_ref().unwrap().rgb[0], 42);
    assert!(!app.paused);
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn open_lumix_for_hardware_test(ctx: &egui::Context) -> DperMeasureApp {
    let mut app = DperMeasureApp::new_with_services(ctx.clone(), false);
    app.refresh_cameras();
    let index = app.cameras.iter()
        .position(|(input, _, _)| matches!(input, camera::CameraInput::LumixUsb))
        .expect("Lumix USB introuvable");
    app.start_camera_index(index).unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    while !app.running && app.pending_camera.is_some() && Instant::now() < deadline {
        app.poll_camera(ctx);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.running, "{}", app.message);
    app
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
#[ignore = "Déclenche l’autofocus sur un Lumix S5 II connecté en PC (Tether), avec un objectif AF."]
fn lumix_usb_hardware_accepts_autofocus_and_resumes_preview() {
    let ctx = egui::Context::default();
    let mut app = open_lumix_for_hardware_test(&ctx);
    app.request_lumix_autofocus(&ctx);
    let deadline = Instant::now() + Duration::from_secs(12);
    while app.pending_autofocus.is_some() && Instant::now() < deadline {
        app.poll_autofocus(&ctx);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(app.autofocus_status.as_deref(), Some("Commande autofocus acceptée par le Lumix."));
    let task = app.camera_task.as_ref().unwrap();
    let _ = task.take_latest_frame();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if task.take_latest_frame().is_some() { return; }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("Le Live View n’a pas fourni de nouvelle image après l’autofocus.");
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
#[ignore = "Déclenche physiquement un Lumix S5 II connecté en PC (Tether), en mode photo JPEG."]
fn lumix_usb_hardware_photo_keeps_the_native_jpeg() {
    let ctx = egui::Context::default();
    let mut app = open_lumix_for_hardware_test(&ctx);
    let preview = app.image.as_ref().unwrap();
    println!("Live View : {} × {}", preview.width, preview.height);
    let dir = tempfile::tempdir().unwrap();
    let photo_path = dir.path().join("lumix.jpg");
    app.queue_lumix_photo(photo_path.clone(), false).unwrap();
    let deadline = Instant::now() + Duration::from_secs(25);
    while app.pending_lumix_photo.is_some() && Instant::now() < deadline {
        app.poll_lumix_photo(&ctx);
        app.poll_camera(&ctx);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.paused && photo_path.is_file(), "{}", app.message);
    let photo = app.image.as_ref().unwrap();
    let file_dims = image::image_dimensions(photo_path).unwrap();
    assert_eq!(file_dims, (photo.width, photo.height));
    println!("Photo JPEG native : {} × {}", photo.width, photo.height);
    assert!(photo.width.max(photo.height) >= 3840 && photo.width.min(photo.height) >= 2160);
}

#[test]
fn slow_consumer_keeps_only_latest_frame_and_frozen_project_survives_resume() {
    let ctx = egui::Context::default();
    let mut app = streaming_app(&ctx);
    for marker in (1..=100).cycle().take(2000) {
        app.camera_task.as_ref().unwrap().publish_test_frame(frame(marker));
    }
    app.poll_camera(&ctx);
    assert_eq!(app.image.as_ref().unwrap().rgb[0], 100);
    assert!(app.camera_task.as_ref().unwrap().take_latest_frame().is_none());

    app.control_mcp_stream("freeze", None).unwrap();
    let frozen_id = app.capture_id.clone();
    let frozen_pixels = app.image.as_ref().unwrap().rgb.clone();
    for marker in 101..=120 {
        app.camera_task.as_ref().unwrap().publish_test_frame(frame(marker));
        app.poll_camera(&ctx);
        assert_eq!(app.capture_id, frozen_id);
        assert_eq!(app.image.as_ref().unwrap().rgb, frozen_pixels);
    }
    app.on_click(Point { x: 20.0, y: 20.0 });
    app.on_click(Point { x: 50.0, y: 20.0 });
    assert_eq!(app.measurements.len(), 1, "{}", app.message);
    let measurement = app.measurements[0].clone();
    assert_eq!(measurement.capture_id, frozen_id);
    assert_eq!(geometry::result(&measurement), "30.0 px (non étalonné)");
    app.toggle_stream_pause();
    assert_eq!(app.confirm_resume_stream, Some((frozen_id.clone(), app.document_revision)));
    assert!(app.paused);
    assert_eq!(app.measurements.len(), 1);
    assert!(app.control_mcp_stream("resume", None).is_err());

    let dir = std::env::temp_dir().join(new_id("dpm88-frozen"));
    let project = dir.join("capture.dperproj");
    app.save_project_to_path(&project, false).unwrap();
    app.camera_task.as_ref().unwrap().publish_test_frame(frame(121));
    app.control_mcp_stream("resume", None).unwrap();
    assert!(!app.paused);
    assert!(app.confirm_resume_stream.is_none());
    assert_ne!(app.capture_id, frozen_id);
    assert!(app.measurements.is_empty());
    app.poll_camera(&ctx);
    assert!(app.image.is_none(), "a frame queued during the freeze must not become live");
    assert!(app.control_mcp_stream("freeze", None).is_err());
    app.camera_task.as_ref().unwrap().publish_test_frame(frame(122));
    app.poll_camera(&ctx);
    assert_eq!(app.image.as_ref().unwrap().rgb[0], 122);

    let mut reopened = DperMeasureApp::new_with_services(ctx.clone(), false);
    reopened.open_project_path(&ctx, &project).unwrap();
    assert_eq!(reopened.capture_id, frozen_id);
    assert_eq!(reopened.image.as_ref().unwrap().rgb, frozen_pixels);
    assert_eq!(reopened.measurements[0].capture_id, frozen_id);
    assert_eq!(reopened.measurements[0].points, measurement.points);
    assert_eq!(geometry::result(&reopened.measurements[0]), geometry::result(&measurement));
    fs::remove_file(&reopened.image.as_ref().unwrap().source).unwrap();
    fs::remove_file(project).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn explicit_resume_without_saving_discards_only_the_frozen_capture_workspace() {
    let ctx = egui::Context::default();
    let mut app = streaming_app(&ctx);
    app.camera_task.as_ref().unwrap().publish_test_frame(frame(70));
    app.poll_camera(&ctx);
    app.freeze_capture();
    let frozen_id = app.capture_id.clone();
    app.on_click(Point { x: 20.0, y: 20.0 });
    app.on_click(Point { x: 50.0, y: 20.0 });

    app.toggle_stream_pause();
    assert!(app.confirm_resume_stream.is_some());
    assert!(app.control_mcp_stream("resume", None).is_err());
    assert_eq!(app.capture_id, frozen_id);
    assert_eq!(app.measurements.len(), 1);

    app.resume_stream(true).unwrap();
    assert!(!app.paused);
    assert!(app.confirm_resume_stream.is_none());
    assert_ne!(app.capture_id, frozen_id);
    assert!(app.measurements.is_empty());
    app.camera_task.as_ref().unwrap().publish_test_frame(frame(71));
    app.poll_camera(&ctx);
    assert_eq!(app.image.as_ref().unwrap().rgb[0], 71);
}

#[test]
fn photo_png_saves_the_stream_without_pausing_and_freeze_does_not_write() {
    let ctx = egui::Context::default();
    let mut app = streaming_app(&ctx);
    app.camera_task.as_ref().unwrap().publish_test_frame(frame(80));
    app.poll_camera(&ctx);
    let folder = tempfile::tempdir().unwrap();
    let capture = app.capture_id.clone();
    let live_photo = folder.path().join("direct.png");
    app.save_chosen_photo(live_photo.clone());
    assert!(live_photo.is_file());
    assert!(!app.paused);
    assert_eq!(app.capture_id, capture);

    app.freeze_capture();
    assert!(app.paused);
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);

    app.capture_delay_seconds = 5;
    let frozen_photo = folder.path().join("figee.png");
    app.save_chosen_photo(frozen_photo.clone());
    assert!(app.capture_timer.is_none());
    assert_eq!(image::open(live_photo).unwrap().into_rgb8(), image::open(frozen_photo).unwrap().into_rgb8());
}

#[test]
fn manual_freeze_cancels_delayed_photo_before_it_can_replace_the_frozen_pixels() {
    let ctx = egui::Context::default();
    let mut app = streaming_app(&ctx);
    app.camera_task.as_ref().unwrap().publish_test_frame(frame(80));
    app.poll_camera(&ctx);
    let destination = std::env::temp_dir().join(format!("{}.png", new_id("dpm88-delayed")));
    app.capture_timer = Some(CaptureTimer {
        destination: destination.clone(), capture_at: Instant::now(), best_frame: Some(frame(99)),
        best_sharpness: 0.0, frames_seen: 1,
    });
    app.control_mcp_stream("freeze", None).unwrap();
    let frozen_id = app.capture_id.clone();
    app.poll_capture_timer();
    assert!(app.capture_timer.is_none());
    assert!(app.paused);
    assert_eq!(app.capture_id, frozen_id);
    assert_eq!(app.image.as_ref().unwrap().rgb[0], 80);
    assert!(!destination.exists());
}
