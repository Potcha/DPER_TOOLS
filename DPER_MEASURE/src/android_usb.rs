//! Android rear camera over a local ADB USB tunnel, using the scrcpy 4.0 server.
use crate::camera::{CameraCommand, CameraMessage, Frame};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{sync_channel, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SCRCPY_VERSION: &str = "4.0";
const CAMERA_FPS: u32 = 30;
// scrcpy 4.0 camera control messages and its logarithmic zoom increment.
const ZOOM_IN: u8 = 19;
const ZOOM_OUT: u8 = 20;
pub(super) const MAX_ZOOM_STEP: u8 = 18;

pub(super) fn zoom_factor(step: u8) -> f32 {
    (1.0_f32 + 1.0 / 16.0).powi(i32::from(step))
}

struct ZoomControl<'a> {
    commands: &'a Receiver<CameraCommand>,
    messages: &'a Sender<CameraMessage>,
}
pub(super) const OPEN_TIMEOUT: Duration = Duration::from_secs(38);
const POLL_INTERVAL: Duration = Duration::from_millis(40);
const UHD_OPTIONS: &[&str] = &[
    "camera_size=3840x2160", "downsize_on_error=false", "video_bit_rate=24000000",
];
const HD_OPTIONS: &[&str] = &["camera_ar=16:9", "max_size=1920"];
static SESSION_SEQUENCE: AtomicU32 = AtomicU32::new(0);

fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn adb() -> Command {
    let mut command = hidden_command(std::env::var_os("ADB").unwrap_or_else(|| "adb".into()));
    command.env_remove("ADB_SERVER_SOCKET")
        .env_remove("ANDROID_ADB_SERVER_ADDRESS")
        .env_remove("ANDROID_ADB_SERVER_PORT");
    command
}

fn bounded_adb(args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut child = adb().args(args).stdin(Stdio::null()).stdout(Stdio::piped())
        .stderr(Stdio::piped()).spawn()
        .map_err(|error| format!("ADB indisponible : {error}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Le téléphone n’a pas répondu à ADB dans le délai prévu.".into());
            }
        }
    }
    let output = child.wait_with_output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ADB : {}", detail.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub(super) fn connected_serial() -> Option<String> {
    let serial = bounded_adb(&["-d", "get-serialno"], Duration::from_secs(2)).ok()?;
    if serial.is_empty() || serial.contains(':') || serial.lines().count() != 1 {
        return None;
    }
    let state = bounded_adb(&["-d", "get-state"], Duration::from_secs(1)).ok()?;
    (state == "device").then_some(serial)
}

fn server_file() -> Result<PathBuf, String> {
    let path = std::env::var_os("DPER_MEASURE_SCRCPY_SERVER")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok().map(|path| path.with_file_name("scrcpy-server-v4.0")));
    path.filter(|path| path.is_file()).ok_or_else(|| {
        "Serveur scrcpy 4.0 introuvable. Placez scrcpy-server-v4.0 à côté de DPER Measure ou indiquez le chemin dans DPER_MEASURE_SCRCPY_SERVER.".into()
    })
}

struct AdbSession<'a> {
    serial: &'a str,
    remote_file: String,
    socket: String,
}

impl AdbSession<'_> {
    fn run(&self, args: &[&str]) -> Result<String, String> {
        let mut command = vec!["-s", self.serial];
        command.extend_from_slice(args);
        bounded_adb(&command, Duration::from_secs(3))
    }
}

impl Drop for AdbSession<'_> {
    fn drop(&mut self) {
        let timeout = Duration::from_secs(1);
        let _ = bounded_adb(&["-s", self.serial, "reverse", "--remove", &self.socket], timeout);
        let _ = bounded_adb(&["-s", self.serial, "shell", "rm", "-f", &self.remote_file], timeout);
    }
}

struct RunningChild(Child);

impl Drop for RunningChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn diagnostic_log() -> Result<File, String> {
    tempfile::tempfile().map_err(|error| format!("Journal de capture USB indisponible : {error}"))
}

fn log_output(log: &File) -> Result<Stdio, String> {
    log.try_clone().map(Stdio::from).map_err(|error| error.to_string())
}

fn append_diagnostic(message: &mut String, stage: &str, mut log: File) {
    let mut bytes = Vec::new();
    if log.seek(SeekFrom::Start(0)).is_ok() {
        let _ = log.take(16_384).read_to_end(&mut bytes);
    }
    let output = String::from_utf8_lossy(&bytes);
    if stage == "Téléphone" && (output.contains("MAX_CAMERAS_IN_USE")
        || output.contains("CAMERA_IN_USE")
        || output.contains("The system-wide limit for number of open cameras has been reached")
        || output.contains("The camera device is already in use")) {
        message.push_str(" La caméra du téléphone est occupée. Quittez l’application Appareil photo sur le téléphone ou arrêtez le flux sans fil Windows, puis relancez le flux USB.");
        return;
    }
    let last = output.lines().rev().find(|line| {
        let line = line.trim_start();
        line.contains("ERROR:") || line.contains("Exception:") || line.starts_with("adb:")
    }).or_else(|| output.lines().find(|line| !line.trim().is_empty()));
    if let Some(line) = last {
        let detail: String = line.trim().chars().take(260).collect();
        message.push_str(&format!(" {stage} : {detail}"));
    }
}

pub(super) fn capture(
    serial: &str,
    stop: &AtomicBool,
    mut publish: impl FnMut(Frame, bool),
    commands: &Receiver<CameraCommand>,
    messages: &Sender<CameraMessage>,
) -> Result<(), String> {
    let file = server_file()?;
    let file = file.to_str().ok_or("Chemin de scrcpy invalide.")?;
    if connected_serial().as_deref() != Some(serial) {
        return Err("Smartphone USB indisponible. Branchez un seul téléphone et autorisez le débogage USB.".into());
    }
    let zoom = ZoomControl { commands, messages };
    capture_preferred(stop, |options, publish| {
        capture_mode(serial, file, options, stop, publish, &zoom)
    }, &mut publish)
}

fn capture_preferred(
    stop: &AtomicBool,
    mut capture_mode: impl FnMut(&[&str], &mut dyn FnMut(Frame, bool)) -> Result<(), String>,
    publish: &mut impl FnMut(Frame, bool),
) -> Result<(), String> {
    let mut started = false;
    let uhd = capture_mode(UHD_OPTIONS, &mut |frame, first| {
        started = true;
        publish(frame, first);
    });
    match uhd {
        Err(uhd_error) if !started && !stop.load(Ordering::Relaxed) =>
            capture_mode(HD_OPTIONS, publish).map_err(|hd_error| {
                format!("Ouverture en 4K puis en Full HD impossible. Full HD : {hd_error} 4K : {uhd_error}")
            }),
        result => result,
    }
}

fn capture_mode(
    serial: &str,
    file: &str,
    options: &[&str],
    stop: &AtomicBool,
    publish: &mut dyn FnMut(Frame, bool),
    zoom: &ZoomControl<'_>,
) -> Result<(), String> {
    if stop.load(Ordering::Relaxed) { return Ok(()); }
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let scid = (time.subsec_nanos() ^ std::process::id()
        ^ SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed)) & 0x7fff_ffff;
    let session = AdbSession {
        serial,
        remote_file: format!("/data/local/tmp/dper-measure-scrcpy-{scid:08x}.jar"),
        socket: format!("localabstract:scrcpy_{scid:08x}"),
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| error.to_string())?;
    listener.set_nonblocking(true).map_err(|error| error.to_string())?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    session.run(&["push", file, &session.remote_file])?;
    session.run(&["reverse", "--no-rebind", &session.socket, &format!("tcp:{port}")])?;
    if stop.load(Ordering::Relaxed) { return Ok(()); }
    let server_log = diagnostic_log()?;
    let mut server = RunningChild(adb().args(["-s", serial, "shell"])
        .arg(format!("CLASSPATH={}", session.remote_file))
        .args(["app_process", "/", "com.genymobile.scrcpy.Server", SCRCPY_VERSION])
        .arg(format!("scid={scid:08x}"))
        .args(["tunnel_forward=false", "video_source=camera", "camera_facing=back",
            "camera_fps=30", "video_codec=h264",
            "audio=false", "control=true", "clipboard_autosync=false", "cleanup=false",
            "raw_stream=true"])
        .args(options)
        .stdin(Stdio::null()).stdout(log_output(&server_log)?).stderr(log_output(&server_log)?)
        .spawn().map_err(|error| format!("Impossible de démarrer scrcpy : {error}"))?);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut video = None;
    let (stream, control) = loop {
        if stop.load(Ordering::Relaxed) { return Ok(()); }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(video) = video.take() { break (video, stream); }
                video = Some(stream);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(format!("Tunnel USB : {error}")),
        }
        if server.0.try_wait().map_err(|error| error.to_string())?.is_some() || Instant::now() >= deadline {
            drop(server);
            let mut error = "La caméra Android n’a pas ouvert les liaisons vidéo et commande USB.".to_owned();
            append_diagnostic(&mut error, "Téléphone", server_log);
            return Err(error);
        }
        thread::sleep(POLL_INTERVAL);
    };
    drop(listener);
    let result = decode_video(stream, control, stop, publish, zoom);
    // Give an already disconnected server time to flush its error before stopping it.
    if result.is_err() && !stop.load(Ordering::Relaxed) {
        let deadline = Instant::now() + Duration::from_millis(400);
        while matches!(server.0.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(POLL_INTERVAL);
        }
    }
    drop(server);
    result.map_err(|mut error| {
        append_diagnostic(&mut error, "Téléphone", server_log);
        error
    })
}

fn decode_video(
    mut stream: TcpStream,
    mut control: TcpStream,
    stop: &AtomicBool,
    publish: &mut dyn FnMut(Frame, bool),
    zoom: &ZoomControl<'_>,
) -> Result<(), String> {
    // On Windows, accept inherits the listener's nonblocking mode.
    stream.set_nonblocking(false).map_err(|error| format!("Liaison vidéo USB : {error}"))?;
    control.set_nonblocking(false).map_err(|error| format!("Commandes USB : {error}"))?;
    control.set_write_timeout(Some(Duration::from_millis(150)))
        .map_err(|error| format!("Commandes USB : {error}"))?;
    let socket = stream.try_clone().map_err(|error| error.to_string())?;
    let decoder_log = diagnostic_log()?;
    let mut decoder = RunningChild(hidden_command("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-framerate", "30", "-probesize", "32768",
            "-analyzeduration", "1", "-threads", "1", "-f", "h264", "-i", "pipe:0",
            "-an", "-vf", "transpose=clock", "-fps_mode", "passthrough",
            "-c:v", "ppm", "-threads:v", "1", "-pix_fmt", "rgb24",
            "-f", "image2pipe", "-flush_packets", "1", "pipe:1"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log_output(&decoder_log)?)
        .spawn().map_err(|error| format!("Impossible de démarrer FFmpeg pour le flux USB : {error}"))?);
    let mut stdin = decoder.0.stdin.take().expect("FFmpeg stdin is piped");
    let mut stdout = BufReader::new(decoder.0.stdout.take().expect("FFmpeg stdout is piped"));
    let pump = thread::spawn(move || io::copy(&mut stream, &mut stdin));
    let (sender, frames) = sync_channel(2);
    let reader = thread::spawn(move || loop {
        let frame = read_frame(&mut stdout);
        let end = frame.is_err();
        if sender.send(frame).is_err() || end { break; }
    });

    let mut dimensions = None;
    let mut last_frame = Instant::now();
    let mut zoom_step = 0u8;
    let result = loop {
        if stop.load(Ordering::Relaxed) { break Ok(()); }
        let mut desired = zoom_step;
        while let Ok(command) = zoom.commands.try_recv() {
            if let CameraCommand::AndroidZoom(step) = command {
                desired = step.min(MAX_ZOOM_STEP);
            }
        }
        while zoom_step != desired {
            let increase = desired > zoom_step;
            if let Err(error) = control.write_all(&[if increase { ZOOM_IN } else { ZOOM_OUT }]) {
                let _ = zoom.messages.send(CameraMessage::ControlError(format!("Zoom Android : {error}")));
                break;
            }
            zoom_step = if increase { zoom_step + 1 } else { zoom_step - 1 };
        }
        match frames.recv_timeout(POLL_INTERVAL) {
            Ok(Ok(frame)) => {
                let size = (frame.width, frame.height);
                if dimensions.is_some_and(|old| old != size) {
                    break Err("La résolution du smartphone a changé. Redémarrez le flux USB avant de mesurer.".into());
                }
                let first = dimensions.replace(size).is_none();
                last_frame = Instant::now();
                publish(frame, first);
            }
            Err(RecvTimeoutError::Timeout) if last_frame.elapsed() < Duration::from_secs(5) => {}
            Ok(Err(error)) if error.kind() != io::ErrorKind::UnexpectedEof =>
                break Err(format!("Trame USB illisible : {error}")),
            Err(RecvTimeoutError::Timeout) => break Err("Le décodeur n’a reçu aucune image USB pendant cinq secondes.".into()),
            _ if dimensions.is_none() => break Err("Le flux USB s’est fermé avant la première image.".into()),
            _ => break Err("Le flux vidéo USB s’est interrompu.".into()),
        }
    };
    let _ = socket.shutdown(Shutdown::Both);
    drop(frames);
    drop(decoder);
    let transfer = pump.join().ok();
    let _ = reader.join();
    result.map_err(|mut error| {
        if dimensions.is_none() {
            if let Some(Ok(bytes)) = transfer.as_ref() {
                error.push_str(&format!(" {bytes} octets transmis au décodeur."));
            } else if let Some(Err(transfer_error)) = transfer.as_ref() {
                error.push_str(&format!(" Liaison vidéo : {transfer_error}."));
            }
        }
        append_diagnostic(&mut error, "FFmpeg", decoder_log);
        error
    })
}

fn read_frame(reader: &mut impl BufRead) -> io::Result<Frame> {
    fn read_line(reader: &mut impl BufRead) -> io::Result<String> {
        let mut line = String::new();
        reader.take(64).read_line(&mut line)?;
        if line.is_empty() {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        if !line.ends_with('\n') {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "en-tête PPM incomplet"));
        }
        Ok(line)
    }

    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "format PPM inattendu");
    if read_line(reader)?.trim() != "P6" { return Err(invalid()); }
    let size = read_line(reader)?;
    let mut size = size.split_ascii_whitespace();
    let width: u32 = size.next().and_then(|part| part.parse().ok()).ok_or_else(invalid)?;
    let height: u32 = size.next().and_then(|part| part.parse().ok()).ok_or_else(invalid)?;
    if size.next().is_some() || !(1..=4096).contains(&width) || !(1..=4096).contains(&height)
        || read_line(reader)?.trim() != "255" {
        return Err(invalid());
    }
    let mut rgb = vec![0; (width * height * 3) as usize];
    reader.read_exact(&mut rgb)?;
    Ok(Frame {
        width, height, rgb, frame_rate: CAMERA_FPS,
        captured_at: SystemTime::now(), received_at: Instant::now(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tries_4k_then_full_hd_when_4k_fails_to_open() {
        let mut attempts = Vec::new();
        let result = capture_preferred(&AtomicBool::new(false), |options, _| {
            attempts.push(options[0].to_owned());
            if options == UHD_OPTIONS {
                Err("Mode indisponible".into())
            } else {
                Ok(())
            }
        }, &mut |_, _| {});
        assert!(result.is_ok());
        assert_eq!(attempts, ["camera_size=3840x2160", "camera_ar=16:9"]);
    }

    #[test]
    fn keeps_the_capture_resolution_after_the_first_frame() {
        let mut attempts = 0;
        let mut published = false;
        let result = capture_preferred(&AtomicBool::new(false), |_, publish| {
            attempts += 1;
            let frame = read_frame(&mut io::Cursor::new(b"P6\n1 1\n255\n\x00\x00\x00")).unwrap();
            publish(frame, true);
            Err("Flux interrompu".into())
        }, &mut |_, _| published = true);
        assert_eq!(result, Err("Flux interrompu".into()));
        assert_eq!(attempts, 1);
        assert!(published);
    }

    #[test]
    fn reads_two_native_frames_without_discarding_rgb_whitespace() {
        let data = b"P6\n1 1\n255\n\x0a\x20\x00P6\n2 1\n255\n\x00\x01\x02\x03\x04\x05";
        let mut input = io::Cursor::new(data);
        let first = read_frame(&mut input).unwrap();
        assert_eq!((first.width, first.height), (1, 1));
        assert_eq!(first.rgb, [10, 32, 0]);
        let second = read_frame(&mut input).unwrap();
        assert_eq!((second.width, second.height), (2, 1));
        assert_eq!(second.rgb, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn rejects_oversized_or_truncated_frames() {
        assert!(read_frame(&mut io::Cursor::new(b"P6\n99999 99999\n255\n")).is_err());
        assert!(read_frame(&mut io::Cursor::new(b"P6\n1 1\n255\n\x00")).is_err());
    }
}
