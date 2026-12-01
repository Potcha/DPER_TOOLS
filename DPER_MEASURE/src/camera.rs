//! Capture des sources vidéo dans un thread dédié, avec un tampon borné.
use nokhwa::{pixel_format::RgbFormat, utils::{CameraControl, CameraFormat, CameraIndex,
    ControlValueDescription, ControlValueSetter, KnownCameraControl, KnownCameraControlFlag,
    RequestedFormat, RequestedFormatType}, Camera};
use nokhwa::FormatDecoder;
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{sync_channel, Receiver, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub frame_rate: u32,
    pub rgb: Vec<u8>,
    pub captured_at: std::time::SystemTime,
    pub received_at: std::time::Instant,
}

pub(super) struct StillPhoto {
    pub(super) jpeg: Vec<u8>,
    pub(super) image: image::RgbImage,
}

pub(super) type StillPhotoResult = Result<StillPhoto, String>;
pub(super) type StillPhotoReply = std::sync::mpsc::Sender<StillPhotoResult>;

#[derive(Clone)]
pub struct CameraMode {
    pub format: CameraFormat,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CameraInput {
    Native(CameraIndex),
    AndroidUsb(String),
    #[cfg(all(windows, target_arch = "x86_64"))]
    LumixUsb,
}

pub(super) const ANDROID_USB_ID_PREFIX: &str = "adb-usb:";
pub(super) const LUMIX_USB_ID_PREFIX: &str = "lumix-usb:";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceKind {
    Microscope,
    Smartphone,
    Camera,
    Webcam,
}

impl SourceKind {
    pub(super) const OPTIONS: [Self; 4] = [Self::Microscope, Self::Smartphone, Self::Camera, Self::Webcam];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Microscope => "Microscope",
            Self::Smartphone => "Smartphone",
            Self::Camera => "Caméra / HDMI",
            Self::Webcam => "Webcam",
        }
    }

    pub(super) fn connection_help(self) -> &'static str {
        match self {
            Self::Microscope => "Branchez le microscope USB, puis cliquez sur Actualiser.",
            Self::Smartphone => "Branchez le téléphone, déverrouillez-le, autorisez le débogage USB, puis cliquez sur Actualiser et sélectionnez Smartphone Android (USB).",
            Self::Camera => "Pour le Lumix en USB, sélectionnez PC (Tether) sur le boîtier et fermez LUMIX Tether. Pour une caméra HDMI, connectez le boîtier de capture. Cliquez ensuite sur Actualiser.",
            Self::Webcam => "Sélectionnez la webcam intégrée ou branchez la webcam USB, puis cliquez sur Actualiser.",
        }
    }

    pub(super) fn suggest(name: &str, device_id: &str) -> Option<Self> {
        let name = name.to_lowercase();
        let matches = |words: &[&str]| words.iter().any(|word| name.contains(*word));
        if matches(&["microscope"]) {
            Some(Self::Microscope)
        } else if matches(&["xiaomi", "redmi", "samsung galaxy", "pixel", "iphone", "droidcam", "windows virtual camera"])
            || device_id.starts_with(ANDROID_USB_ID_PREFIX) {
            Some(Self::Smartphone)
        } else if matches(&["hdmi", "capture", "cam link", "lumix", "usb video"]) {
            Some(Self::Camera)
        } else if matches(&["webcam", "integrated camera", "logitech"])
            || device_id.to_ascii_lowercase().contains("vid_046d")
        {
            Some(Self::Webcam)
        } else {
            None
        }
    }
}

#[cfg(test)]
#[test]
fn camera_source_suggestions_cover_the_four_categories_and_allow_unknown_devices() {
    use SourceKind::{Camera, Microscope, Smartphone, Webcam};

    for (name, id, expected) in [
        ("Digital Microscope", "", Some(Microscope)),
        ("Xiaomi 13T (Windows Virtual Camera)", "", Some(Smartphone)),
        ("Xiaomi 13T (USB Webcam)", "", Some(Smartphone)),
        ("Smartphone Android (USB)", "adb-usb:1234", Some(Smartphone)),
        ("HDMI Video Capture", "", Some(Camera)),
        ("Logitech Webcam C930e", "", Some(Webcam)),
        ("PC Camera", "usb#vid_046d", Some(Webcam)),
        ("Generic Imaging Device", "", None),
    ] {
        assert!(SourceKind::suggest(name, id) == expected, "unexpected source suggestion for {name}");
    }
}

#[derive(Clone, Debug)]
pub enum CameraControlValue {
    Integer { value: i64, range: Option<(i64, i64)>, step: i64 },
    Float { value: f64, range: Option<(f64, f64)>, step: f64 },
    Boolean { value: bool },
    Enum { value: i64, options: Vec<i64> },
    Text { value: String },
    ReadOnly(String),
}
#[derive(Clone, Debug)]
pub struct CameraControlSetting {
    pub id: KnownCameraControl,
    pub name: String,
    pub value: CameraControlValue,
    pub writable: bool,
    pub flags: String,
    pub active: bool,
}
pub enum CameraMessage {
    Opened { format: CameraFormat, modes: Vec<CameraMode> },
    Controls(Vec<CameraControlSetting>),
    ControlUpdated(CameraControlSetting),
    ControlError(String),
    Error(String),
}
pub struct CameraTask {
    pub receiver: Receiver<CameraMessage>,
    latest_frame: Arc<Mutex<Option<Frame>>>,
    commands: SyncSender<CameraCommand>,
    still_photos: Option<SyncSender<StillPhotoReply>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    wait_for_usb_cleanup: bool,
}
pub(super) enum CameraCommand {
    SetControl(KnownCameraControl, ControlValueSetter),
    Autofocus(std::sync::mpsc::Sender<Result<(), String>>),
    AndroidZoom(u8),
}
impl Drop for CameraTask {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if self.wait_for_usb_cleanup {
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

impl CameraTask {
    pub(super) fn request_android_zoom(&self, step: u8) -> Result<(), String> {
        self.commands.try_send(CameraCommand::AndroidZoom(step))
            .map_err(|error| format!("Commande zoom non transmise : {error}"))
    }

    pub(super) fn request_autofocus(&self) -> Result<Receiver<Result<(), String>>, String> {
        let (reply, result) = std::sync::mpsc::channel();
        self.commands.try_send(CameraCommand::Autofocus(reply))
            .map_err(|error| format!("Commande autofocus non transmise : {error}"))?;
        Ok(result)
    }

    pub(super) fn supports_still_photo(&self) -> bool {
        self.still_photos.is_some()
    }

    pub(super) fn request_still_photo(&self) -> Result<Receiver<StillPhotoResult>, String> {
        let requests = self.still_photos.as_ref().ok_or("La caméra active ne permet pas cette prise de vue.")?;
        let (reply, result) = std::sync::mpsc::channel();
        requests.try_send(reply).map_err(|error| format!("Déclenchement photo non transmis : {error}"))?;
        Ok(result)
    }

    /// Takes the newest decoded frame. The camera thread replaces stale pending frames.
    pub fn take_latest_frame(&self) -> Option<Frame> {
        self.latest_frame.lock().ok()?.take()
    }

    #[cfg(test)]
    pub(super) fn publish_test_frame(&self, frame: Frame) {
        publish_latest_frame(&self.latest_frame, frame);
    }

    pub fn set_control(&self, id: KnownCameraControl, value: ControlValueSetter) -> Result<(), String> {
        self.commands.try_send(CameraCommand::SetControl(id, value))
            .map_err(|error| format!("Commande caméra non transmise : {error}"))
    }
}

fn publish_latest_frame(slot: &Mutex<Option<Frame>>, frame: Frame) {
    if let Ok(mut slot) = slot.lock() {
        *slot = Some(frame);
    }
}

pub(super) fn control_is_writable(settings: &[CameraControlSetting], id: KnownCameraControl) -> bool {
    settings.iter().any(|setting| setting.id == id && setting.active && setting.writable)
}

pub(super) fn devices() -> Vec<(CameraInput, String, String)> {
    let native = nokhwa::native_api_backend()
        .and_then(|api| nokhwa::query(api).ok())
        .unwrap_or_default();
    let mut devices = Vec::new();
    if let Some(serial) = super::android_usb::connected_serial() {
        let id = format!("{ANDROID_USB_ID_PREFIX}{serial}");
        devices.push((CameraInput::AndroidUsb(serial), "Smartphone Android (USB)".into(), id));
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    devices.extend(super::lumix_usb::devices().into_iter().map(|(model, id)| {
        (CameraInput::LumixUsb, format!("Lumix {model} (USB)"), id)
    }));
    devices.extend(native.into_iter().map(|device| {
        (CameraInput::Native(device.index().clone()), device.human_name(), device.misc().trim().to_owned())
    }));
    devices
}

pub(super) fn select_format(formats: &[CameraFormat], requested: Option<CameraFormat>) -> Result<CameraFormat, String> {
    match requested {
        Some(format) if formats.contains(&format) => Ok(format),
        Some(format) => Err(format!("Mode caméra indisponible : {format:?}.")),
        None => formats.first().copied().ok_or_else(|| "Aucun format caméra compatible avec le décodage RGB.".into()),
    }
}

fn resolution_priority(format: &CameraFormat) -> u8 {
    match (format.width(), format.height(), format.frame_rate()) {
        (3840, 2160, _) => 0,
        (1920, 1080, 30) => 1,
        _ => 2,
    }
}

#[cfg(test)]
#[test]
fn automatic_resolution_prefers_native_4k_and_preserves_explicit_choice() {
    use nokhwa::utils::FrameFormat;

    let hd = CameraFormat::new_from(1280, 720, FrameFormat::NV12, 30);
    let full_hd = CameraFormat::new_from(1920, 1080, FrameFormat::NV12, 30);
    let uhd = CameraFormat::new_from(3840, 2160, FrameFormat::NV12, 30);
    let mut formats = [hd, full_hd, uhd];
    formats.sort_by_key(resolution_priority);

    assert_eq!(select_format(&formats, None), Ok(uhd));
    assert_eq!(select_format(&formats[1..], None), Ok(full_hd));
    assert_eq!(select_format(&[hd], None), Ok(hd));
    assert_eq!(select_format(&formats, Some(hd)), Ok(hd));
    assert!(select_format(&[hd], Some(uhd)).is_err());
}

#[cfg(test)]
pub(super) fn simulated_open() -> (CameraTask, std::sync::mpsc::Sender<CameraMessage>) {
    let (messages, receiver) = std::sync::mpsc::channel();
    let (commands, _) = sync_channel(1);
    let task = CameraTask {
        receiver, latest_frame: Arc::new(Mutex::new(None)), commands, still_photos: None,
        stop: Arc::new(AtomicBool::new(false)), worker: None, wait_for_usb_cleanup: false,
    };
    (task, messages)
}

#[cfg(test)]
pub(super) fn simulated_lumix() -> (CameraTask, Receiver<StillPhotoReply>) {
    let (mut task, _) = simulated_open();
    let (sender, receiver) = sync_channel(1);
    task.still_photos = Some(sender);
    (task, receiver)
}

pub(super) fn start(input: CameraInput, device_id: String, requested_mode: Option<CameraFormat>, mut previous: Option<CameraTask>) -> CameraTask {
    let wait_for_usb_cleanup = matches!(&input, CameraInput::AndroidUsb(_));
    let (tx, rx) = std::sync::mpsc::channel::<CameraMessage>();
    let (command_tx, command_rx) = sync_channel::<CameraCommand>(16);
    #[cfg(all(windows, target_arch = "x86_64"))]
    let (still_photos, photo_requests) = if matches!(&input, CameraInput::LumixUsb) {
        let (sender, receiver) = sync_channel::<StillPhotoReply>(1);
        (Some(sender), Some(receiver))
    } else {
        (None, None)
    };
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    let still_photos = None;
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    let latest_frame = Arc::new(Mutex::new(None));
    let frame_slot = latest_frame.clone();
    let worker = thread::spawn(move || {
        if let Some(previous) = previous.as_mut() {
            previous.stop.store(true, Ordering::Relaxed);
            if let Some(worker) = previous.worker.take() { let _ = worker.join(); }
        }
        if signal.load(Ordering::Relaxed) { return; }
        let publish = |frame: Frame, first: bool| {
            let format = first.then(|| CameraFormat::new_from(frame.width, frame.height,
                nokhwa::utils::FrameFormat::RAWRGB, frame.frame_rate));
            publish_latest_frame(&frame_slot, frame);
            if let Some(format) = format {
                let _ = tx.send(CameraMessage::Opened { format, modes: Vec::new() });
            }
        };
        let result = match input {
            CameraInput::Native(index) => {
                capture_native(index, device_id, requested_mode, &signal, command_rx, &frame_slot, &tx);
                return;
            }
            CameraInput::AndroidUsb(serial) => super::android_usb::capture(&serial, &signal, publish, &command_rx, &tx),
            #[cfg(all(windows, target_arch = "x86_64"))]
            CameraInput::LumixUsb => super::lumix_usb::capture(&device_id, &signal, publish,
                photo_requests.as_ref().expect("Lumix photo channel"), &command_rx),
        };
        if let Err(error) = result {
            if !signal.load(Ordering::Relaxed) {
                let _ = tx.send(CameraMessage::Error(error));
            }
        }
    });
    CameraTask { receiver: rx, latest_frame, commands: command_tx, still_photos, stop, worker: Some(worker), wait_for_usb_cleanup }
}

fn capture_native(
    index: CameraIndex,
    device_id: String,
    requested_mode: Option<CameraFormat>,
    signal: &AtomicBool,
    command_rx: Receiver<CameraCommand>,
    frame_slot: &Mutex<Option<Frame>>,
    tx: &std::sync::mpsc::Sender<CameraMessage>,
) {
        let requested = RequestedFormat::new::<RgbFormat>(RequestedFormatType::AbsoluteHighestFrameRate);
        let Some(backend) = nokhwa::native_api_backend() else {
            let _ = tx.send(CameraMessage::Error("Aucun pilote caméra natif disponible.".into()));
            return;
        };
        let mut camera = match Camera::with_backend(index, requested, backend) {
            Ok(cam) => cam,
            Err(e) => { let _ = tx.send(CameraMessage::Error(e.to_string())); return; }
        };
        if device_id.is_empty() || camera.info().misc().trim() != device_id {
            let _ = tx.send(CameraMessage::Error("L’identifiant de la caméra ouverte ne correspond plus au périphérique sélectionné. Actualisez la liste.".into()));
            return;
        }
        let mut formats = camera.compatible_camera_formats().unwrap_or_default().into_iter()
            .filter(|format| RgbFormat::FORMATS.contains(&format.format()))
            .collect::<Vec<_>>();
        formats.sort_by_key(|format| {
            let description = format!("{:?}", format.format()).to_ascii_uppercase();
            let transport_priority = if description.contains("MJPEG") || description.contains("MJP") {
                0_u8
            } else if description.contains("YUYV") || description.contains("YUY2") {
                1_u8
            } else {
                2_u8
            };
            let pixels = u64::from(format.width()) * u64::from(format.height());
            (resolution_priority(format), transport_priority,
                std::cmp::Reverse(pixels), std::cmp::Reverse(format.frame_rate()))
        });
        let modes = formats.iter().copied().map(|format| CameraMode {
            label: format!("{} × {} · {} i/s · {:?}", format.width(), format.height(),
                format.frame_rate(), format.format()),
            format,
        }).collect();
        let selected = match select_format(&formats, requested_mode) {
            Ok(format) => format,
            Err(error) => { let _ = tx.send(CameraMessage::Error(error)); return; }
        };
        let request = RequestedFormat::new::<RgbFormat>(RequestedFormatType::Exact(selected));
        if let Err(error) = camera.set_camera_requset(request) {
            let _ = tx.send(CameraMessage::Error(format!("Mode caméra indisponible : {error}")));
            return;
        }
        if let Err(e) = camera.open_stream() {
            let _ = tx.send(CameraMessage::Error(format!("Impossible d’ouvrir le mode {selected:?} : {e}")));
            return;
        }
        let media_foundation = backend == nokhwa::utils::ApiBackend::MediaFoundation;
        let actual = camera.camera_format();
        if !matches_open_format(selected, actual, media_foundation) {
            let _ = tx.send(CameraMessage::Error(format!("Mode ouvert par le pilote ({actual:?}) différent du mode demandé ({selected:?}).")));
            return;
        }
        let controls = camera.camera_controls().unwrap_or_default().iter()
            .map(camera_control_setting).collect::<Vec<_>>();
        let mut opening = Some((modes, controls));
        let mut previous_timestamp = None;
        let mut frame_intervals = Vec::with_capacity(5);
        let nominal_frame_rate = selected.frame_rate();
        let mut frame_rate = nominal_frame_rate;
        while !signal.load(Ordering::Relaxed) {
            while let Ok(command) = command_rx.try_recv() {
                match command {
                    CameraCommand::AndroidZoom(_) => {}
                    CameraCommand::Autofocus(reply) => {
                        let _ = reply.send(Err("Le pilote ne fournit pas de déclenchement autofocus ponctuel.".into()));
                    }
                    CameraCommand::SetControl(id, value) => {
                        let settings = camera.camera_controls().unwrap_or_default().iter()
                            .map(camera_control_setting).collect::<Vec<_>>();
                        if !control_is_writable(&settings, id) {
                            let _ = tx.send(CameraMessage::ControlError(format!("Réglage {id:?} absent, inactif ou en lecture seule.")));
                            continue;
                        }
                        match camera.set_camera_control(id, value) {
                        Ok(()) => match camera.camera_control(id) {
                            Ok(control) => { let _ = tx.send(CameraMessage::ControlUpdated(camera_control_setting(&control))); }
                            Err(error) => { let _ = tx.send(CameraMessage::ControlError(error.to_string())); }
                        },
                        Err(error) => { let _ = tx.send(CameraMessage::ControlError(error.to_string())); }
                        }
                    }
                }
            }
            let first_frame = opening.is_some();
            let frame = camera.frame().and_then(|buffer| {
                let received_at = std::time::Instant::now();
                let captured_at = buffer.capture_timestamp().filter(|_| media_foundation)
                    .and_then(|timestamp| std::time::UNIX_EPOCH.checked_add(timestamp))
                    .unwrap_or_else(std::time::SystemTime::now);
                buffer.decode_image::<RgbFormat>()
                    .map(|img| (img, buffer.source_frame_format(), buffer.capture_timestamp(), captured_at, received_at))
            });
            match frame {
                Ok((img, source_format, timestamp, captured_at, received_at)) => {
                    let (width, height) = img.dimensions();
                    if first_frame && (!matches_open_format(selected, camera.camera_format(), media_foundation)
                        || width != selected.width() || height != selected.height() || source_format != selected.format()) {
                        let _ = tx.send(CameraMessage::Error(format!("Première trame incompatible avec le mode demandé ({selected:?}).")));
                        break;
                    }
                    // Nokhwa's Windows backend returns the denominator of MF_MT_FRAME_RATE
                    // as the frame rate. Confirm the cadence from Media Foundation timestamps.
                    if first_frame && media_foundation {
                        if let Some(timestamp) = timestamp {
                            if let Some(delta) = previous_timestamp
                                .and_then(|previous| timestamp.checked_sub(previous))
                                .filter(|delta| !delta.is_zero()) {
                                frame_intervals.push(delta);
                            }
                            previous_timestamp = Some(timestamp);
                        }
                        if frame_intervals.len() < 5 { continue; }
                        let observed = median_frame_rate(&mut frame_intervals);
                        match startup_frame_rate(nominal_frame_rate, observed, requested_mode.is_some()) {
                            Ok(rate) => frame_rate = rate,
                            Err(error) => {
                                let _ = tx.send(CameraMessage::Error(error));
                                break;
                            }
                        }
                    }
                    publish_latest_frame(frame_slot, Frame {
                        width, height, frame_rate, rgb: img.into_raw(), captured_at, received_at,
                    });
                    if let Some((modes, controls)) = opening.take() {
                        let _ = tx.send(CameraMessage::Opened { format: selected, modes });
                        let _ = tx.send(CameraMessage::Controls(controls));
                    }
                },
                Err(e) => {
                    let _ = tx.send(CameraMessage::Error(e.to_string()));
                    break;
                }
            }
        }
        let _ = camera.stop_stream();
}

fn matches_open_format(expected: CameraFormat, reported: CameraFormat, media_foundation: bool) -> bool {
    if media_foundation {
        expected.resolution() == reported.resolution() && expected.format() == reported.format()
    } else {
        expected == reported
    }
}

fn median_frame_rate(intervals: &mut [std::time::Duration]) -> f64 {
    intervals.sort_unstable();
    1.0 / intervals[intervals.len() / 2].as_secs_f64()
}

fn startup_frame_rate(nominal: u32, observed: f64, explicit_mode: bool) -> Result<u32, String> {
    let tolerance = if explicit_mode { 0.05 } else { 0.10 };
    if (observed - f64::from(nominal)).abs() <= tolerance * f64::from(nominal) {
        Ok(nominal)
    } else if explicit_mode {
        Err(format!("Cadence mesurée {observed:.1} i/s différente des {nominal} i/s demandées."))
    } else {
        Ok(observed.round().max(1.0) as u32)
    }
}

#[cfg(test)]
#[test]
fn automatic_mode_accepts_startup_cadence_variation() {
    assert_eq!(startup_frame_rate(30, 31.6, false), Ok(30));
    assert_eq!(startup_frame_rate(30, 7.8, false), Ok(8));
    assert_eq!(startup_frame_rate(30, 29.97, true), Ok(30));
    assert!(startup_frame_rate(30, 7.8, true).is_err());
}

#[cfg(test)]
#[test]
fn media_foundation_uses_sample_intervals_instead_of_reported_denominator() {
    use nokhwa::utils::FrameFormat;
    use std::time::Duration;

    let expected = CameraFormat::new_from(1920, 1080, FrameFormat::NV12, 30);
    let reported = CameraFormat::new_from(1920, 1080, FrameFormat::NV12, 1);
    assert!(matches_open_format(expected, reported, true));
    assert!(!matches_open_format(expected, reported, false));
    let mut intervals = [33, 34, 33, 67, 33].map(Duration::from_millis);
    assert!((median_frame_rate(&mut intervals) - 30.0).abs() < 1.0);
}

fn camera_control_setting(control: &CameraControl) -> CameraControlSetting {
    let value = match control.description() {
        ControlValueDescription::Integer { value, step, .. } => CameraControlValue::Integer {
            value: *value, range: None, step: (*step).max(1),
        },
        ControlValueDescription::IntegerRange { min, max, value, step, .. } => CameraControlValue::Integer {
            value: *value,
            range: ((*min).saturating_add(1) <= (*max).saturating_sub(1))
                .then_some(((*min).saturating_add(1), (*max).saturating_sub(1))),
            step: (*step).max(1),
        },
        ControlValueDescription::Float { value, step, .. } => CameraControlValue::Float {
            value: *value, range: None, step: step.abs().max(0.001),
        },
        ControlValueDescription::FloatRange { min, max, value, step, .. } => CameraControlValue::Float {
            value: *value,
            range: {
                let margin = step.abs().max(1e-9);
                (*min + margin < *max - margin).then_some((*min + margin, *max - margin))
            },
            step: step.abs().max(0.001),
        },
        ControlValueDescription::Boolean { value, .. } => CameraControlValue::Boolean { value: *value },
        ControlValueDescription::Enum { value, possible, .. } => CameraControlValue::Enum {
            value: *value, options: possible.clone(),
        },
        ControlValueDescription::String { value, .. } => CameraControlValue::Text { value: value.clone() },
        other => CameraControlValue::ReadOnly(format!("{other:?}")),
    };
    let flags = control.flag().iter().map(|flag| format!("{flag:?}")).collect::<Vec<_>>().join(", ");
    let writable = !control.flag().contains(&KnownCameraControlFlag::ReadOnly)
        && !control.flag().contains(&KnownCameraControlFlag::Disabled)
        && !matches!(value, CameraControlValue::ReadOnly(_));
    CameraControlSetting {
        id: control.control(), name: control.name().to_owned(), value, writable,
        flags, active: control.active(),
    }
}

enum RecorderMessage { Frame(Vec<u8>, u64, std::time::Instant), Stop }

pub(super) fn unix_ms(at: std::time::SystemTime) -> u64 {
    at.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
        .try_into().unwrap_or(u64::MAX)
}

/// Streams bounded RGB frames to a local FFmpeg process without blocking the UI thread.
pub struct VideoRecorder {
    sender: SyncSender<RecorderMessage>,
    worker: Option<JoinHandle<Result<Vec<u64>, String>>>,
    dropped_frames: Arc<AtomicU64>,
    expected_rgb_len: usize,
}

impl VideoRecorder {
    pub fn start(path: &Path, width: u32, height: u32, frame_rate: u32) -> Result<Self, String> {
        let expected_rgb_len = (width as usize).checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(3))
            .filter(|length| *length > 0)
            .ok_or_else(|| "Dimensions invalides pour l'enregistrement vidéo.".to_owned())?;
        let frame_rate = frame_rate.max(1);
        let dimensions = format!("{width}x{height}");
        let rate = frame_rate.to_string();
        let output = path.to_string_lossy().into_owned();
        let mut child = Command::new("ffmpeg")
            .arg("-y").arg("-hide_banner").arg("-loglevel").arg("error")
            .arg("-f").arg("rawvideo").arg("-pixel_format").arg("rgb24")
            .arg("-video_size").arg(&dimensions).arg("-framerate").arg(&rate)
            .arg("-i").arg("pipe:0")
            .arg("-vf").arg("crop=trunc(iw/2)*2:trunc(ih/2)*2")
            .arg("-an").arg("-c:v").arg("libx264").arg("-preset").arg("ultrafast")
            .arg("-crf").arg("18").arg("-pix_fmt").arg("yuv420p")
            .arg("-movflags").arg("+faststart").arg(&output)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("FFmpeg indisponible; vidéo MP4 non démarrée : {error}"))?;
        let Some(mut stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Le flux d'entrée FFmpeg n'a pas pu être ouvert.".into());
        };
        let (sender, receiver) = sync_channel::<RecorderMessage>(2);
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let dropped_by_writer = dropped_frames.clone();
        let worker = thread::spawn(move || {
            let mut timestamps = Vec::new();
            let mut first_frame = None;
            let mut previous_frame: Option<(Vec<u8>, u64)> = None;
            while let Ok(message) = receiver.recv() {
                match message {
                    RecorderMessage::Frame(rgb, timestamp, received_at) => {
                        let origin = *first_frame.get_or_insert(received_at);
                        let elapsed = received_at.saturating_duration_since(origin);
                        let slot = (elapsed.as_secs_f64() * f64::from(frame_rate)).round() as usize;
                        if slot < timestamps.len() {
                            dropped_by_writer.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        // Rawvideo has no timestamps. Hold the previous image across any missed
                        // slots so FFmpeg's fixed frame rate preserves the acquisition speed.
                        let write = (|| {
                            if let Some((previous_rgb, previous_time)) = previous_frame.as_ref() {
                                while timestamps.len() < slot {
                                    stdin.write_all(previous_rgb)?;
                                    timestamps.push(*previous_time);
                                }
                            }
                            stdin.write_all(&rgb)
                        })();
                        if let Err(error) = write {
                            drop(stdin);
                            let _ = child.kill();
                            let stderr = child.wait_with_output().ok()
                                .map(|output| String::from_utf8_lossy(&output.stderr).trim().to_owned())
                                .filter(|value| !value.is_empty()).unwrap_or_default();
                            return Err(if stderr.is_empty() {
                                format!("Écriture du flux vidéo impossible : {error}")
                            } else { format!("Écriture vidéo impossible : {error} · {stderr}") });
                        }
                        timestamps.push(timestamp);
                        previous_frame = Some((rgb, timestamp));
                    }
                    RecorderMessage::Stop => break,
                }
            }
            drop(stdin);
            let output = child.wait_with_output()
                .map_err(|error| format!("Fermeture de FFmpeg impossible : {error}"))?;
            if !output.status.success() {
                return Err(format!("FFmpeg a échoué : {}", String::from_utf8_lossy(&output.stderr).trim()));
            }
            if timestamps.is_empty() { return Err("Aucune trame vidéo enregistrée.".into()); }
            Ok(timestamps)
        });
        Ok(Self { sender, worker: Some(worker), dropped_frames, expected_rgb_len })
    }

    /// Return true when the frame entered the bounded queue; full queues drop new frames.
    pub fn submit_frame(&self, frame: &Frame) -> bool {
        if frame.rgb.len() != self.expected_rgb_len { return false; }
        match self.sender.try_send(RecorderMessage::Frame(frame.rgb.clone(), unix_ms(frame.captured_at), frame.received_at)) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.dropped_frames.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    pub fn finish(mut self) -> Result<(Vec<u64>, u64), String> {
        let _ = self.sender.send(RecorderMessage::Stop);
        let worker = self.worker.take().ok_or_else(|| "Tâche d'enregistrement déjà fermée.".to_owned())?;
        let written = worker.join().map_err(|_| "La tâche d'enregistrement vidéo s'est arrêtée anormalement.".to_owned())??;
        Ok((written, self.dropped_frames.load(Ordering::Relaxed)))
    }
}

impl Drop for VideoRecorder {
    fn drop(&mut self) {
        if self.worker.is_some() { let _ = self.sender.try_send(RecorderMessage::Stop); }
    }
}
