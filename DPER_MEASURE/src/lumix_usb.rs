//! Live View and photo capture over Panasonic's Windows x64 SDK.
use crate::camera::{CameraCommand, Frame, StillPhoto, LUMIX_USB_ID_PREFIX};
use std::{
    ffi::CStr,
    mem::{size_of, size_of_val, MaybeUninit},
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    },
};

const DEVICE_LIMIT: usize = 512;
const QUALITY_LIMIT: usize = 1024;
const JPEG_CAPACITY: usize = 1024 * 1024;
const SDK_BUSY: u32 = 0x0004_0004;
const SESSION_VERSION: u32 = 0x0001_0001;
const EVENT_REQUEST_TRANSFER: u32 = 0x1000_0043;
const CARDLESS_OBJECT: u32 = 0x1234_5678;
const SHUTTER_SINGLE: u32 = 0x0300_0011;
const AUTOFOCUS_SINGLE: u32 = 0x0300_0024;
const SAVE_ON_CAMERA: u16 = 0;
const SAVE_ON_PC: u16 = 1;
const JPEG_OBJECT: u32 = 1;
const MAX_PHOTO_BYTES: u64 = 128 * 1024 * 1024;
const PHOTO_BLOCK_BYTES: usize = 10 * 1024 * 1024;
const PHOTO_TIMEOUT: Duration = Duration::from_secs(15);
static SDK_ACCESS: Mutex<()> = Mutex::new(());
static LAST_DEVICES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static PHOTO_TRANSFER: Mutex<Option<PhotoTransfer>> = Mutex::new(None);

#[repr(C)]
struct DeviceInfo {
    index: u32,
    maker: [u16; 256],
    maker_len: u32,
    model: [u16; 256],
    model_len: u32,
}

#[repr(C)]
struct DeviceList {
    count: u32,
    ids: [*const u16; DEVICE_LIMIT],
    info: [DeviceInfo; DEVICE_LIMIT],
}

#[derive(Clone, Copy)]
#[repr(C, packed)]
struct Quality {
    resolution: u32,
    frame_size: u16,
    fps: u16,
}

#[repr(C, packed)]
struct QualityList {
    count: u16,
    entry_size: u16,
    entries: [Quality; QUALITY_LIMIT],
}

// Lmx_lib_type.h declares the enumeration before LMX_lib_def.h packs RecControl.
#[repr(C)]
struct ControlParameters {
    count: u16,
    values: [u32; 512],
    available: u8,
}

#[repr(C, packed)]
struct RecControl {
    id: u32,
    parameters: ControlParameters,
}

impl RecControl {
    fn new(id: u32) -> Self {
        Self {
            id,
            parameters: ControlParameters { count: 0, values: [0; 512], available: 0 },
        }
    }
}

type Status = unsafe extern "system" fn(*mut u32) -> u8;
type OpenSession = unsafe extern "system" fn(u32, *mut u32, *mut u32) -> u8;
type ReadLiveView = unsafe extern "system" fn(
    *mut u8,
    *mut u32,
    *mut u8,
    *mut u32,
    *mut u8,
    *mut u32,
    *mut u8,
    *mut u32,
    *mut u32,
) -> u8;

type NotifyCallback = unsafe extern "system" fn(u32, u32) -> i32;

#[derive(Clone, Copy)]
struct PhotoApi {
    open_session: OpenSession,
    register: unsafe extern "system" fn(u32, NotifyCallback) -> u32,
    unregister: unsafe extern "system" fn(u32) -> u32,
    get_target: unsafe extern "system" fn(*mut u16, *mut u32) -> u8,
    set_target: unsafe extern "system" fn(u16, *mut u32) -> u8,
    shoot: unsafe extern "system" fn(*mut RecControl, *mut u32) -> u8,
    get_format: unsafe extern "system" fn(u32, *mut u32, *mut u32) -> u8,
    get_size: unsafe extern "system" fn(u32, *mut u64, *mut u32) -> u8,
    get_block: unsafe extern "system" fn(u32, *mut u8, u64, u32, *mut u32) -> u8,
    skip: unsafe extern "system" fn(u32, *mut u32) -> u8,
}

impl PhotoApi {
    fn load(library: &Library) -> Result<Self, String> {
        macro_rules! symbol {
            ($name:literal) => {
                unsafe { std::mem::transmute(library.symbol($name)?) }
            };
        }
        Ok(Self {
            open_session: symbol!(c"LMX_func_api_Open_Session"),
            register: symbol!(c"LMX_func_api_Reg_NotifyCallback"),
            unregister: symbol!(c"LMX_func_api_Delete_CallBackInfo"),
            get_target: symbol!(c"LMX_func_api_SetupFilesConfig_Get_Target"),
            set_target: symbol!(c"LMX_func_api_SetupFilesConfig_Set_Target"),
            shoot: symbol!(c"LMX_func_api_Rec_Ctrl_Release"),
            get_format: symbol!(c"LMX_func_api_Get_Object_FormatType"),
            get_size: symbol!(c"LMX_func_api_Get_Object_DataSize"),
            get_block: symbol!(c"LMX_func_api_Get_Partial_ObjectEx"),
            skip: symbol!(c"LMX_func_api_Skip_Object_Transfer"),
        })
    }

    fn download(self, handle: u32) -> Result<Option<Vec<u8>>, String> {
        let mut format = 0;
        status("Lecture du format de la photo Lumix", |error| unsafe {
            (self.get_format)(handle, &mut format, error)
        })?;
        if format != JPEG_OBJECT {
            return Ok(None);
        }
        let mut size = 0;
        status("Lecture de la taille de la photo Lumix", |error| unsafe {
            (self.get_size)(handle, &mut size, error)
        })?;
        if !(1..=MAX_PHOTO_BYTES).contains(&size) {
            return Err(format!(
                "Taille de la photo Lumix non prise en charge ({size} octets)."
            ));
        }
        let mut jpeg = Vec::new();
        jpeg.try_reserve_exact(size as usize)
            .map_err(|error| format!("Mémoire insuffisante pour la photo Lumix : {error}"))?;
        jpeg.resize(size as usize, 0);
        let mut offset = 0;
        for block in jpeg.chunks_mut(PHOTO_BLOCK_BYTES) {
            status("Transfert de la photo Lumix", |error| unsafe {
                (self.get_block)(
                    handle,
                    block.as_mut_ptr(),
                    offset,
                    block.len() as u32,
                    error,
                )
            })?;
            offset += block.len() as u64;
        }
        Ok(Some(jpeg))
    }
}

struct PhotoTransfer {
    api: PhotoApi,
    reply: Sender<Result<Option<Vec<u8>>, String>>,
    jpeg_received: bool,
}

unsafe extern "system" fn on_photo_transfer(event: u32, handle: u32) -> i32 {
    if event != EVENT_REQUEST_TRANSFER {
        return -1;
    }
    let Ok(mut active) = PHOTO_TRANSFER.lock() else {
        return -1;
    };
    let Some(transfer) = active.as_mut() else {
        return -1;
    };
    let handle = if handle == 0 { CARDLESS_OBJECT } else { handle };
    // Panasonic's ActionParameters01 sample transfers the object inside the callback.
    let result = if transfer.jpeg_received {
        Ok(None)
    } else {
        transfer.api.download(handle)
    };
    if matches!(&result, Ok(Some(_))) {
        transfer.jpeg_received = true;
    } else {
        let mut error = 0;
        unsafe { (transfer.api.skip)(handle, &mut error) };
    }
    let _ = transfer.reply.send(result);
    0
}

struct Library(HMODULE);

impl Library {
    fn open() -> Result<Self, String> {
        let path = std::env::var_os("DPER_MEASURE_LUMIX_SDK").map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok().map(|exe| exe.with_file_name("Lmxptpif.dll")))
            .filter(|path| path.is_file())
            .ok_or("DLL Panasonic introuvable. Indiquez le chemin du fichier Lmxptpif.dll dans DPER_MEASURE_LUMIX_SDK.")?;
        let path = std::path::absolute(path).map_err(|error| error.to_string())?;
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let handle = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        };
        if handle.is_null() {
            return Err(format!(
                "Impossible de charger le SDK Panasonic : {}.",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self(handle))
    }

    fn symbol(&self, name: &CStr) -> Result<unsafe extern "system" fn() -> isize, String> {
        unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }.ok_or_else(|| {
            format!(
                "Fonction absente du SDK Panasonic : {}.",
                name.to_string_lossy()
            )
        })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

struct Sdk {
    _library: Library,
    enumerate: unsafe extern "system" fn(*mut DeviceList, *mut u32) -> u8,
    select: unsafe extern "system" fn(u32, *mut DeviceList, *mut u32) -> u8,
    close_device: Status,
    close_session: Status,
    start: Status,
    stop: Status,
    read: ReadLiveView,
    list_quality: unsafe extern "system" fn(*mut QualityList, *mut u32) -> u8,
    get_quality: unsafe extern "system" fn(*mut Quality, *mut u32) -> u8,
    set_quality: unsafe extern "system" fn(Quality, *mut u32) -> u8,
}

impl Sdk {
    fn open() -> Result<Self, String> {
        let library = Library::open()?;
        // These signatures and calling conventions come from LMX_func_api.h.
        macro_rules! symbol {
            ($name:literal) => {
                unsafe { std::mem::transmute(library.symbol($name)?) }
            };
        }
        let init: unsafe extern "system" fn() = symbol!(c"LMX_func_api_Init");
        let sdk = Self {
            enumerate: symbol!(c"LMX_func_api_Get_PnPDeviceInfo"),
            select: symbol!(c"LMX_func_api_Select_PnPDevice"),
            close_device: symbol!(c"LMX_func_api_Close_Device"),
            close_session: symbol!(c"LMX_func_api_Close_Session"),
            start: symbol!(c"LMX_func_api_Ctrl_LiveView_Start"),
            stop: symbol!(c"LMX_func_api_Ctrl_LiveView_Stop"),
            read: symbol!(c"LMX_func_api_Get_LiveView_data"),
            list_quality: symbol!(c"LMX_func_api_LiveView_Str_Get_Recom_Img"),
            get_quality: symbol!(c"LMX_func_api_LiveView_Str_Get_Trans_Img"),
            set_quality: symbol!(c"LMX_func_api_LiveView_Str_Set_Trans_Img"),
            _library: library,
        };
        unsafe {
            init();
        }
        Ok(sdk)
    }

    fn scan(&self) -> Result<Box<DeviceList>, String> {
        // Zero is valid for all SDK fields. Initialize on the heap because the table is large.
        let mut list = Box::<DeviceList>::new_uninit();
        unsafe {
            list.as_mut_ptr().write_bytes(0, 1);
            status("Détection du Lumix", |error| {
                (self.enumerate)(list.as_mut_ptr(), error)
            })?;
            Ok(list.assume_init())
        }
    }
}

impl Drop for Sdk {
    fn drop(&mut self) {
        unsafe {
            (self.close_device)(ptr::null_mut());
        }
    }
}

fn wide_string(text: &[u16]) -> String {
    let end = text
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

impl DeviceList {
    fn entries(&self) -> impl Iterator<Item = (usize, String, String)> + '_ {
        let count = (self.count as usize).min(DEVICE_LIMIT);
        self.info[..count]
            .iter()
            .zip(&self.ids[..count])
            .enumerate()
            .filter_map(|(index, (info, &id))| {
                let model = wide_string(&info.model);
                if id.is_null() || !model.starts_with("DC-S5M2") {
                    return None;
                }
                // Windows supplies a NUL-terminated device identifier, valid while the SDK is open.
                let size = (0..4096).find(|&offset| unsafe { *id.add(offset) } == 0)?;
                let id = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(id, size) });
                if id.is_empty() {
                    return None;
                }
                Some((index, model, format!("{LUMIX_USB_ID_PREFIX}{id}")))
            })
    }
}

pub(super) fn devices() -> Vec<(String, String)> {
    // The vendor DLL owns one global session. Refresh leaves a running session alone.
    let Ok(_guard) = SDK_ACCESS.try_lock() else {
        return LAST_DEVICES
            .lock()
            .map(|devices| devices.clone())
            .unwrap_or_default();
    };
    let found = Sdk::open()
        .and_then(|sdk| {
            sdk.scan().map(|list| {
                list.entries()
                    .map(|(_, model, id)| (model, id))
                    .collect::<Vec<_>>()
            })
        })
        .unwrap_or_default();
    if let Ok(mut devices) = LAST_DEVICES.lock() {
        devices.clone_from(&found);
    }
    found
}

fn status(operation: &str, call: impl FnOnce(*mut u32) -> u8) -> Result<(), String> {
    let mut error = 0;
    if call(&mut error) == 1 {
        Ok(())
    } else {
        Err(format!(
            "{operation} impossible (SDK Panasonic, 0x{error:08X})."
        ))
    }
}

struct Session<'a> {
    sdk: &'a Sdk,
    streaming: bool,
    restore_quality: Option<Quality>,
    preview_quality: Option<Quality>,
}

struct RemoteSession<'a>(&'a Sdk);

impl Drop for RemoteSession<'_> {
    fn drop(&mut self) {
        let mut error = 0;
        unsafe { (self.0.close_session)(&mut error); }
    }
}

struct PhotoSession {
    api: PhotoApi,
    previous_target: Option<u16>,
}

impl Drop for PhotoSession {
    fn drop(&mut self) {
        let mut error = 0;
        unsafe {
            if let Some(target) = self.previous_target {
                (self.api.set_target)(target, &mut error);
            }
        }
    }
}

struct PhotoCallback(PhotoApi);

impl PhotoCallback {
    fn register(
        api: PhotoApi,
        reply: Sender<Result<Option<Vec<u8>>, String>>,
    ) -> Result<Self, String> {
        *PHOTO_TRANSFER
            .lock()
            .map_err(|_| "Le transfert photo Lumix est indisponible.")? = Some(PhotoTransfer {
            api,
            reply,
            jpeg_received: false,
        });
        let status = unsafe { (api.register)(EVENT_REQUEST_TRANSFER, on_photo_transfer) };
        if status == 0 {
            Ok(Self(api))
        } else {
            if let Ok(mut active) = PHOTO_TRANSFER.lock() {
                *active = None;
            }
            Err(format!("Inscription aux notifications photo Lumix impossible (SDK Panasonic, 0x{status:08X})."))
        }
    }
}

impl Drop for PhotoCallback {
    fn drop(&mut self) {
        unsafe { (self.0.unregister)(EVENT_REQUEST_TRANSFER) };
        if let Ok(mut transfer) = PHOTO_TRANSFER.lock() {
            *transfer = None;
        }
    }
}

impl PhotoSession {
    fn shoot(&mut self, stop: &AtomicBool) -> Result<Vec<u8>, String> {
        let api = self.api;
        let mut target = 0;
        status("Lecture de la destination photo Lumix", |error| unsafe {
            (api.get_target)(&mut target, error)
        })?;
        if target == SAVE_ON_CAMERA {
            status(
                "Activation du transfert photo Lumix vers le PC",
                |error| unsafe { (api.set_target)(SAVE_ON_PC, error) },
            )?;
            self.previous_target = Some(target);
        }

        let (tx, rx) = mpsc::channel();
        let _callback = PhotoCallback::register(api, tx)?;
        let mut control = RecControl::new(SHUTTER_SINGLE);
        status("Déclenchement de la photo Lumix", |error| unsafe {
            (api.shoot)(&mut control, error)
        })?;

        let start = Instant::now();
        let mut other_format = false;
        while start.elapsed() < PHOTO_TIMEOUT && !stop.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(Some(jpeg))) => return Ok(jpeg),
                Ok(Ok(None)) => other_format = true,
                Ok(Err(error)) => return Err(error),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        if stop.load(Ordering::Relaxed) {
            Err("La capture photo Lumix a été interrompue.".into())
        } else if other_format {
            Err("Le Lumix n’a pas transféré de JPEG. Activez la qualité JPEG ou RAW + JPEG sur le boîtier.".into())
        } else {
            Err("Le Lumix n’a pas transféré la photo dans le délai prévu. Vérifiez le mode photo du boîtier.".into())
        }
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        unsafe {
            if self.streaming {
                (self.sdk.stop)(ptr::null_mut());
            }
            if let Some(quality) = self.restore_quality {
                (self.sdk.set_quality)(quality, ptr::null_mut());
            }
            (self.sdk.close_session)(ptr::null_mut());
        }
    }
}

fn best_modes(settings: &[Quality]) -> Vec<Quality> {
    let mut modes: Vec<_> = settings
        .iter()
        .copied()
        .filter(|quality| {
            let (width, height) = (quality.resolution >> 16, quality.resolution & 0xffff);
            width > 0 && height > 0 && quality.fps > 0
        })
        .collect();
    modes.sort_by_key(|quality| {
        let pixels = (quality.resolution >> 16) * (quality.resolution & 0xffff);
        std::cmp::Reverse((pixels, quality.frame_size, quality.fps))
    });
    modes
}

impl<'sdk> Session<'sdk> {
    fn start_preview(&mut self) -> Result<(), String> {
        status("Démarrage du Live View", |error| unsafe {
            (self.sdk.start)(error)
        })?;
        self.streaming = true;
        Ok(())
    }

    fn open_remote_session(&mut self, open: OpenSession) -> Result<RemoteSession<'sdk>, String> {
        status("Mise en pause du Live View Lumix", |error| unsafe {
            (self.sdk.stop)(error)
        })?;
        self.streaming = false;

        let mut device_version = 0;
        status("Ouverture de la session de commande Lumix", |error| unsafe {
            open(SESSION_VERSION, &mut device_version, error)
        })?;
        Ok(RemoteSession(self.sdk))
    }

    fn autofocus(&self) -> Result<(), String> {
        let library = &self.sdk._library;
        let autofocus: unsafe extern "system" fn(*mut RecControl, *mut u32) -> u8 =
            unsafe { std::mem::transmute(library.symbol(c"LMX_func_api_Rec_Ctrl_AF_AE")?) };
        let mut control = RecControl::new(AUTOFOCUS_SINGLE);
        status("Déclenchement autofocus Lumix", |error| unsafe { autofocus(&mut control, error) })
    }

    fn capture_photo(&mut self, stop: &AtomicBool) -> Result<StillPhoto, String> {
        let api = PhotoApi::load(&self.sdk._library)?;
        let remote = self.open_remote_session(api.open_session)?;
        let jpeg = PhotoSession {
            api,
            previous_target: None,
        }
        .shoot(stop)?;
        drop(remote);
        let image = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .map_err(|error| format!("Photo JPEG Lumix illisible : {error}"))?
            .into_rgb8();
        Ok(StillPhoto { jpeg, image })
    }

    fn choose_quality(&mut self) -> u32 {
        let mut current = MaybeUninit::<Quality>::zeroed();
        let mut settings = MaybeUninit::<QualityList>::zeroed();
        let mut error = 0;
        unsafe {
            let original = ((self.sdk.get_quality)(current.as_mut_ptr(), &mut error) == 1)
                .then(|| current.assume_init());
            if (self.sdk.list_quality)(settings.as_mut_ptr(), &mut error) == 1 {
                let settings = settings.assume_init();
                if usize::from(settings.entry_size) == size_of::<Quality>() {
                    let count = usize::from(settings.count).min(QUALITY_LIMIT);
                    // Copy the packed array to aligned storage before slicing it.
                    let entries = settings.entries;
                    for quality in best_modes(&entries[..count]) {
                        if (self.sdk.set_quality)(quality, &mut error) == 1 {
                            self.restore_quality = original;
                            self.preview_quality = Some(quality);
                            return u32::from(quality.fps);
                        }
                    }
                }
            }
            original.map_or(15, |quality| u32::from(quality.fps).max(1))
        }
    }
}

pub(super) fn capture(
    device_id: &str,
    stop: &AtomicBool,
    mut publish: impl FnMut(Frame, bool),
    photo_requests: &Receiver<Sender<Result<StillPhoto, String>>>,
    commands: &Receiver<CameraCommand>,
) -> Result<(), String> {
    let _guard = SDK_ACCESS
        .try_lock()
        .map_err(|_| "Le SDK Lumix traite déjà une autre demande.")?;
    let sdk = Sdk::open()?;
    let mut list = sdk.scan()?;
    let index = list
        .entries()
        .find(|(_, _, id)| id == device_id)
        .map(|(index, _, _)| index)
        .ok_or("Lumix USB introuvable. Sélectionnez PC (Tether), puis actualisez la liste.")?;
    status("Connexion au Lumix USB", |error| unsafe {
        (sdk.select)(index as u32, list.as_mut(), error)
    })
    .map_err(|error| format!("{error} Fermez LUMIX Tether si le boîtier y est ouvert."))?;
    let mut session = Session {
        sdk: &sdk,
        streaming: false,
        restore_quality: None,
        preview_quality: None,
    };
    let fps = session.choose_quality();
    session.start_preview()?;

    let mut jpeg = vec![0; JPEG_CAPACITY];
    // Match the metadata buffers in the Panasonic Live View sample.
    let mut histogram = [0u32; 19];
    let mut posture = 0u16;
    let mut level = [0i16; 2];
    let mut dimensions = None;
    let mut last_frame = Instant::now();
    let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
    while !stop.load(Ordering::Relaxed) {
        if let Ok(CameraCommand::Autofocus(reply)) = commands.try_recv() {
            let _ = reply.send(session.autofocus());
            last_frame = Instant::now();
        } else if let Ok(reply) = photo_requests.try_recv() {
            let _ = reply.send(session.capture_photo(stop));
            last_frame = Instant::now();
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if !session.streaming {
            if let Some(quality) = session.preview_quality {
                let mut error = 0;
                unsafe { (sdk.set_quality)(quality, &mut error); }
            }
            session.start_preview()?;
        }
        let tick = Instant::now();
        let mut received = 0;
        let mut error = 0;
        let mut histogram_size = size_of_val(&histogram) as u32;
        let mut posture_size = size_of_val(&posture) as u32;
        let mut level_size = size_of_val(&level) as u32;
        let result = unsafe {
            (sdk.read)(
                histogram.as_mut_ptr().cast(),
                &mut histogram_size,
                ptr::from_mut(&mut posture).cast(),
                &mut posture_size,
                level.as_mut_ptr().cast(),
                &mut level_size,
                jpeg.as_mut_ptr(),
                &mut received,
                &mut error,
            )
        };
        if result == 1 && received != 0 {
            let bytes = jpeg
                .get(..received as usize)
                .ok_or("Le SDK Panasonic a renvoyé une taille JPEG invalide.")?;
            let rgb = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
                .map_err(|error| format!("Image Live View Lumix illisible : {error}"))?
                .into_rgb8();
            let size = rgb.dimensions();
            if dimensions.is_some_and(|current| current != size) {
                return Err(
                    "La résolution du Lumix a changé. Redémarrez le flux avant de mesurer.".into(),
                );
            }
            let first = dimensions.replace(size).is_none();
            last_frame = Instant::now();
            publish(
                Frame {
                    width: size.0,
                    height: size.1,
                    frame_rate: fps,
                    rgb: rgb.into_raw(),
                    captured_at: SystemTime::now(),
                    received_at: last_frame,
                },
                first,
            );
        } else if result != 1 && error != SDK_BUSY {
            return Err(format!(
                "Lecture du Live View Lumix impossible (SDK Panasonic, 0x{error:08X})."
            ));
        } else if last_frame.elapsed() >= Duration::from_secs(5) {
            return Err("Le Live View Lumix ne fournit plus d’image.".into());
        }
        thread::sleep(interval.saturating_sub(tick.elapsed()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooses_native_resolution_before_bitrate_and_frame_rate() {
        let modes = best_modes(&[
            Quality {
                resolution: (1920 << 16) | 1080,
                frame_size: 80,
                fps: 60,
            },
            Quality {
                resolution: 0,
                frame_size: 100,
                fps: 60,
            },
            Quality {
                resolution: (3840 << 16) | 2160,
                frame_size: 20,
                fps: 25,
            },
            Quality {
                resolution: (3840 << 16) | 2160,
                frame_size: 30,
                fps: 25,
            },
        ]);
        let values: Vec<_> = modes
            .iter()
            .map(|mode| (mode.resolution, mode.frame_size, mode.fps))
            .collect();
        assert_eq!(
            values,
            [
                ((3840 << 16) | 2160, 30, 25),
                ((3840 << 16) | 2160, 20, 25),
                ((1920 << 16) | 1080, 80, 60)
            ]
        );
    }
}
