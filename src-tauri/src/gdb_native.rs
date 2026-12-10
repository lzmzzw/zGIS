//! Minimal GDAL C ABI adapter, used in the isolated worker (and statically linked in gdb-wasm).
//! All loaded function pointers remain owned by `Gdal` for their complete lifetime.
#[cfg(not(target_os = "emscripten"))]
use libloading::Library;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    ffi::{c_char, c_double, c_int, c_uint, c_void, CStr, CString},
    fs, io,
    path::{Path, PathBuf},
    ptr,
    sync::Mutex,
};
#[cfg(not(target_os = "emscripten"))]
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

type Handle = *mut c_void;
type Strings = *const *const c_char;
type ErrorHandler = Option<unsafe extern "C" fn(c_int, c_int, *const c_char)>;
const MAX_RESULT: usize = 100 * 1024 * 1024;
const MAX_FIELD_BYTES: usize = 1024 * 1024;
const MAX_COORDS: usize = 2_000_000;
const MAX_FEATURE_COORDS: usize = 1_000_000;
#[cfg(target_os = "emscripten")]
const MAX_ZIP_UNCOMPRESSED: u64 = 200 * 1024 * 1024;
#[cfg(not(target_os = "emscripten"))]
const MAX_ZIP_UNCOMPRESSED: u64 = 8 * 1024 * 1024 * 1024;
static ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

unsafe extern "C" fn error_handler(class: c_int, _code: c_int, message: *const c_char) {
    if class >= 2 {
        if let Ok(mut errors) = ERRORS.lock() {
            if errors.len() < 16 { errors.push(text(message).chars().take(2048).collect()); }
        }
    }
}
fn clear_errors() { if let Ok(mut errors) = ERRORS.lock() { errors.clear(); } }
fn check_errors() -> Result<(), String> {
    let mut errors = ERRORS.lock().map_err(|_| "GDB_GDAL_ERROR: diagnostics unavailable")?;
    if errors.is_empty() { Ok(()) } else { Err(format!("GDB_GDAL_ERROR: {}", std::mem::take(&mut *errors).join("; "))) }
}
fn text(value: *const c_char) -> String {
    if value.is_null() { String::new() } else { unsafe { CStr::from_ptr(value) }.to_string_lossy().into_owned() }
}
fn cstring(value: &str) -> Result<CString, String> { CString::new(value).map_err(|_| "GDB_VALUE_INVALID: embedded NUL".into()) }

#[cfg(not(target_os = "emscripten"))]
#[allow(non_snake_case)]
struct GpkgApi {
    RegisterOGRGeoPackage: unsafe extern "C" fn(),
    GDALGetDriverByName: unsafe extern "C" fn(*const c_char) -> Handle,
    GDALCreate: unsafe extern "C" fn(Handle, *const c_char, c_int, c_int, c_int, c_int, Strings) -> Handle,
    GDALDatasetCreateLayer: unsafe extern "C" fn(Handle, *const c_char, Handle, c_int, Strings) -> Handle,
    GDALDatasetStartTransaction: unsafe extern "C" fn(Handle, c_int) -> c_int,
    GDALDatasetCommitTransaction: unsafe extern "C" fn(Handle) -> c_int,
    OGR_Fld_Create: unsafe extern "C" fn(*const c_char, c_int) -> Handle,
    OGR_Fld_SetSubType: unsafe extern "C" fn(Handle, c_int),
    OGR_Fld_Destroy: unsafe extern "C" fn(Handle),
    OGR_L_CreateField: unsafe extern "C" fn(Handle, Handle, c_int) -> c_int,
    OGR_F_Create: unsafe extern "C" fn(Handle) -> Handle,
    OGR_F_SetFieldString: unsafe extern "C" fn(Handle, c_int, *const c_char),
    OGR_F_SetFieldInteger64: unsafe extern "C" fn(Handle, c_int, i64),
    OGR_F_SetFieldDouble: unsafe extern "C" fn(Handle, c_int, c_double),
    OGR_F_SetFieldNull: unsafe extern "C" fn(Handle, c_int),
    OGR_F_SetGeometryDirectly: unsafe extern "C" fn(Handle, Handle) -> c_int,
    OGR_G_CreateFromWkb: unsafe extern "C" fn(*const c_void, Handle, *mut Handle, c_int) -> c_int,
    OGR_G_DestroyGeometry: unsafe extern "C" fn(Handle),
    OGR_L_CreateFeature: unsafe extern "C" fn(Handle, Handle) -> c_int,
}

#[cfg(not(target_os = "emscripten"))]
#[allow(non_snake_case)]
impl GpkgApi {
    unsafe fn try_from_library(library: &Library) -> Result<Option<Self>, String> {
        let Ok(reg) = library.get::<unsafe extern "C" fn()>(b"RegisterOGRGeoPackage\0") else {
            return Ok(None);
        };
        macro_rules! sym {
            ($name:ident: $ty:ty) => {
                *library
                    .get::<$ty>(concat!(stringify!($name), "\0").as_bytes())
                    .map_err(|_| concat!("GPKG_RUNTIME_INVALID: missing ", stringify!($name)))?
            };
        }
        Ok(Some(Self {
            RegisterOGRGeoPackage: *reg,
            GDALGetDriverByName: sym!(GDALGetDriverByName: unsafe extern "C" fn(*const c_char) -> Handle),
            GDALCreate: sym!(GDALCreate: unsafe extern "C" fn(Handle, *const c_char, c_int, c_int, c_int, c_int, Strings) -> Handle),
            GDALDatasetCreateLayer: sym!(GDALDatasetCreateLayer: unsafe extern "C" fn(Handle, *const c_char, Handle, c_int, Strings) -> Handle),
            GDALDatasetStartTransaction: sym!(GDALDatasetStartTransaction: unsafe extern "C" fn(Handle, c_int) -> c_int),
            GDALDatasetCommitTransaction: sym!(GDALDatasetCommitTransaction: unsafe extern "C" fn(Handle) -> c_int),
            OGR_Fld_Create: sym!(OGR_Fld_Create: unsafe extern "C" fn(*const c_char, c_int) -> Handle),
            OGR_Fld_SetSubType: sym!(OGR_Fld_SetSubType: unsafe extern "C" fn(Handle, c_int)),
            OGR_Fld_Destroy: sym!(OGR_Fld_Destroy: unsafe extern "C" fn(Handle)),
            OGR_L_CreateField: sym!(OGR_L_CreateField: unsafe extern "C" fn(Handle, Handle, c_int) -> c_int),
            OGR_F_Create: sym!(OGR_F_Create: unsafe extern "C" fn(Handle) -> Handle),
            OGR_F_SetFieldString: sym!(OGR_F_SetFieldString: unsafe extern "C" fn(Handle, c_int, *const c_char)),
            OGR_F_SetFieldInteger64: sym!(OGR_F_SetFieldInteger64: unsafe extern "C" fn(Handle, c_int, i64)),
            OGR_F_SetFieldDouble: sym!(OGR_F_SetFieldDouble: unsafe extern "C" fn(Handle, c_int, c_double)),
            OGR_F_SetFieldNull: sym!(OGR_F_SetFieldNull: unsafe extern "C" fn(Handle, c_int)),
            OGR_F_SetGeometryDirectly: sym!(OGR_F_SetGeometryDirectly: unsafe extern "C" fn(Handle, Handle) -> c_int),
            OGR_G_CreateFromWkb: sym!(OGR_G_CreateFromWkb: unsafe extern "C" fn(*const c_void, Handle, *mut Handle, c_int) -> c_int),
            OGR_G_DestroyGeometry: sym!(OGR_G_DestroyGeometry: unsafe extern "C" fn(Handle)),
            OGR_L_CreateFeature: sym!(OGR_L_CreateFeature: unsafe extern "C" fn(Handle, Handle) -> c_int),
        }))
    }
}

#[cfg(not(target_os = "emscripten"))]
const CRS_TRANSFORM_CACHE_CAPACITY: usize = 32;

#[cfg(not(target_os = "emscripten"))]
struct CachedCrsTransform {
    key: (String, String),
    stages: Vec<Handle>,
    target_is_geog: bool,
    approximate_datum: bool,
}

#[cfg(not(target_os = "emscripten"))]
unsafe impl Send for CachedCrsTransform {}

macro_rules! gdal_api {
    ($($name:ident: unsafe extern "C" fn($($arg:ty),*) $(-> $ret:ty)?;)+) => {
        #[allow(non_snake_case)]
        struct Gdal {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)+
            #[cfg(not(target_os = "emscripten"))]
            gpkg: Option<GpkgApi>,
            #[cfg(not(target_os = "emscripten"))]
            crs_cache: Mutex<VecDeque<CachedCrsTransform>>,
            #[cfg(not(target_os = "emscripten"))]
            _library: Library,
        }
        #[cfg(not(target_os = "emscripten"))]
        impl Drop for Gdal {
            fn drop(&mut self) {
                if let Ok(mut cache) = self.crs_cache.lock() {
                    for entry in cache.drain(..) {
                        for handle in entry.stages {
                            if !handle.is_null() {
                                unsafe { (self.OCTDestroyCoordinateTransformation)(handle); }
                            }
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "emscripten")]
        #[allow(non_snake_case)]
        mod gdal_link {
            use super::*;
            extern "C" { $(pub fn $name($(_: $arg),*) $(-> $ret)?;)+ }
        }
        #[allow(non_snake_case)]
        impl Gdal {
            #[cfg(not(target_os = "emscripten"))]
            unsafe fn from_library(library: Library) -> Result<Self, String> {
                $(let $name = *library.get::<unsafe extern "C" fn($($arg),*) $(-> $ret)?>(concat!(stringify!($name), "\0").as_bytes()).map_err(|_| concat!("GDB_RUNTIME_INVALID: missing ", stringify!($name)))?;)+
                let gpkg = GpkgApi::try_from_library(&library)?;
                Ok(Self { $($name,)+ gpkg, crs_cache: Mutex::new(VecDeque::with_capacity(CRS_TRANSFORM_CACHE_CAPACITY)), _library: library })
            }
            #[cfg(target_os = "emscripten")]
            fn from_static() -> Self { Self { $($name: gdal_link::$name,)+ } }
        }
    }
}
gdal_api! {
    RegisterOGROpenFileGDB: unsafe extern "C" fn();
    GDALOpenEx: unsafe extern "C" fn(*const c_char, c_uint, Strings, Strings, Strings) -> Handle;
    GDALClose: unsafe extern "C" fn(Handle) -> c_int;
    GDALDatasetGetLayerCount: unsafe extern "C" fn(Handle) -> c_int;
    GDALDatasetGetLayer: unsafe extern "C" fn(Handle, c_int) -> Handle;
    GDALGetMetadataItem: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> *const c_char;
    GDALDatasetGetFieldDomain: unsafe extern "C" fn(Handle, *const c_char) -> Handle;
    GDALDatasetGetRootGroup: unsafe extern "C" fn(Handle) -> Handle;
    GDALGroupGetGroupNames: unsafe extern "C" fn(Handle, Strings) -> *mut *mut c_char;
    GDALGroupGetVectorLayerNames: unsafe extern "C" fn(Handle, Strings) -> *mut *mut c_char;
    GDALGroupOpenGroup: unsafe extern "C" fn(Handle, *const c_char, Strings) -> Handle;
    GDALGroupRelease: unsafe extern "C" fn(Handle);
    CSLDestroy: unsafe extern "C" fn(*mut *mut c_char);
    CPLSetConfigOption: unsafe extern "C" fn(*const c_char, *const c_char);
    CPLSetErrorHandler: unsafe extern "C" fn(ErrorHandler) -> ErrorHandler;
    VSIFree: unsafe extern "C" fn(Handle);
    OGR_L_GetName: unsafe extern "C" fn(Handle) -> *const c_char;
    OGR_L_GetGeomType: unsafe extern "C" fn(Handle) -> c_int;
    OGR_L_GetSpatialRef: unsafe extern "C" fn(Handle) -> Handle;
    OGR_L_GetLayerDefn: unsafe extern "C" fn(Handle) -> Handle;
    OGR_L_GetFIDColumn: unsafe extern "C" fn(Handle) -> *const c_char;
    OGR_L_GetFeatureCount: unsafe extern "C" fn(Handle, c_int) -> i64;
    OGR_L_ResetReading: unsafe extern "C" fn(Handle);
    OGR_L_GetNextFeature: unsafe extern "C" fn(Handle) -> Handle;
    OGR_L_SetSpatialFilterRect: unsafe extern "C" fn(Handle, c_double, c_double, c_double, c_double);
    OGR_L_SetIgnoredFields: unsafe extern "C" fn(Handle, Strings) -> c_int;
    OGR_FD_GetFieldCount: unsafe extern "C" fn(Handle) -> c_int;
    OGR_FD_GetFieldDefn: unsafe extern "C" fn(Handle, c_int) -> Handle;
    OGR_Fld_GetNameRef: unsafe extern "C" fn(Handle) -> *const c_char;
    OGR_Fld_GetAlternativeNameRef: unsafe extern "C" fn(Handle) -> *const c_char;
    OGR_Fld_GetType: unsafe extern "C" fn(Handle) -> c_int;
    OGR_Fld_GetSubType: unsafe extern "C" fn(Handle) -> c_int;
    OGR_Fld_IsNullable: unsafe extern "C" fn(Handle) -> c_int;
    OGR_Fld_GetDomainName: unsafe extern "C" fn(Handle) -> *const c_char;
    OGR_GetFieldTypeName: unsafe extern "C" fn(c_int) -> *const c_char;
    OGR_FldDomain_GetDescription: unsafe extern "C" fn(Handle) -> *const c_char;
    OGR_FldDomain_GetDomainType: unsafe extern "C" fn(Handle) -> c_int;
    OGR_F_IsFieldSetAndNotNull: unsafe extern "C" fn(Handle, c_int) -> c_int;
    OGR_F_GetFieldAsInteger64: unsafe extern "C" fn(Handle, c_int) -> i64;
    OGR_F_GetFieldAsDouble: unsafe extern "C" fn(Handle, c_int) -> c_double;
    OGR_F_GetFieldAsString: unsafe extern "C" fn(Handle, c_int) -> *const c_char;
    OGR_F_GetFID: unsafe extern "C" fn(Handle) -> i64;
    OGR_F_GetGeometryRef: unsafe extern "C" fn(Handle) -> Handle;
    OGR_F_Destroy: unsafe extern "C" fn(Handle);
    OGR_G_GetGeometryType: unsafe extern "C" fn(Handle) -> c_int;
    OGR_G_IsEmpty: unsafe extern "C" fn(Handle) -> c_int;
    OGR_G_Is3D: unsafe extern "C" fn(Handle) -> c_int;
    OGR_G_IsMeasured: unsafe extern "C" fn(Handle) -> c_int;
    OGR_G_GetGeometryCount: unsafe extern "C" fn(Handle) -> c_int;
    OGR_G_GetGeometryRef: unsafe extern "C" fn(Handle, c_int) -> Handle;
    OGR_G_GetPointCount: unsafe extern "C" fn(Handle) -> c_int;
    OGR_G_GetX: unsafe extern "C" fn(Handle, c_int) -> c_double;
    OGR_G_GetY: unsafe extern "C" fn(Handle, c_int) -> c_double;
    OGR_G_GetZ: unsafe extern "C" fn(Handle, c_int) -> c_double;
    OSRClone: unsafe extern "C" fn(Handle) -> Handle;
    OSRCloneGeogCS: unsafe extern "C" fn(Handle) -> Handle;
    OSRNewSpatialReference: unsafe extern "C" fn(*const c_char) -> Handle;
    OSRDestroySpatialReference: unsafe extern "C" fn(Handle);
    OSRImportFromEPSG: unsafe extern "C" fn(Handle, c_int) -> c_int;
    OSRSetFromUserInput: unsafe extern "C" fn(Handle, *const c_char) -> c_int;
    OSRAutoIdentifyEPSG: unsafe extern "C" fn(Handle) -> c_int;
    OSRExportToWkt: unsafe extern "C" fn(Handle, *mut *mut c_char) -> c_int;
    OSRGetAuthorityName: unsafe extern "C" fn(Handle, *const c_char) -> *const c_char;
    OSRGetAuthorityCode: unsafe extern "C" fn(Handle, *const c_char) -> *const c_char;
    OSRSetAxisMappingStrategy: unsafe extern "C" fn(Handle, c_int);
    OSRSetPROJSearchPaths: unsafe extern "C" fn(Strings);
    OSRSetPROJEnableNetwork: unsafe extern "C" fn(c_int);
    OSRIsGeographic: unsafe extern "C" fn(Handle) -> c_int;
    OSRIsProjected: unsafe extern "C" fn(Handle) -> c_int;
    OSRIsCompound: unsafe extern "C" fn(Handle) -> c_int;
    OCTNewCoordinateTransformationOptions: unsafe extern "C" fn() -> Handle;
    OCTCoordinateTransformationOptionsSetBallparkAllowed: unsafe extern "C" fn(Handle, c_int) -> c_int;
    OCTCoordinateTransformationOptionsSetOnlyBest: unsafe extern "C" fn(Handle, bool) -> c_int;
    OCTDestroyCoordinateTransformationOptions: unsafe extern "C" fn(Handle);
    OCTNewCoordinateTransformationEx: unsafe extern "C" fn(Handle, Handle, Handle) -> Handle;
    OCTDestroyCoordinateTransformation: unsafe extern "C" fn(Handle);
    OCTTransform: unsafe extern "C" fn(Handle, c_int, *mut c_double, *mut c_double, *mut c_double) -> c_int;
    OCTTransformBounds: unsafe extern "C" fn(Handle, c_double, c_double, c_double, c_double, *mut c_double, *mut c_double, *mut c_double, *mut c_double, c_int) -> c_int;
}

#[allow(non_snake_case)]
impl Gdal {
    fn load(root: &Path) -> Result<Self, String> {
        if !root.join("proj/proj.db").is_file() || !root.join("data").is_dir() { return Err("GDB_RUNTIME_MISSING: bundled GDAL/PROJ data unavailable".into()); }
        #[cfg(not(target_os = "emscripten"))]
        let api = {
        let native = root.join("native");
        #[cfg(windows)]
        let candidates = ["gdal.dll", "gdal313.dll", "gdal312.dll"];
        #[cfg(target_os = "macos")]
        let candidates = ["libgdal.dylib", "libgdal.39.dylib", "libgdal.38.dylib", "libgdal.37.dylib"];
        #[cfg(not(any(windows, target_os = "macos")))]
        let candidates = ["libgdal.so", "libgdal.so.38"];
        let file = candidates.iter().map(|name| native.join(name)).find(|p| p.is_file()).ok_or("GDB_RUNTIME_MISSING: bundled GDAL native library unavailable")?;
        // In worker mode only; changes never affect the host's library search directory.
        #[cfg(windows)]
        {
            #[link(name = "kernel32")]
            extern "system" { fn SetDllDirectoryW(path: *const u16) -> i32; }
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = native.as_os_str().encode_wide().chain(Some(0)).collect();
            if unsafe { SetDllDirectoryW(wide.as_ptr()) } == 0 { return Err("GDB_RUNTIME_INVALID: cannot configure bundled DLL directory".into()); }
        }
        unsafe { Self::from_library(Library::new(file).map_err(|e| format!("GDB_RUNTIME_INVALID: cannot load bundled GDAL ({e})"))?)? }
        };
        #[cfg(target_os = "emscripten")]
        let api = Self::from_static();
        unsafe {
            (api.CPLSetErrorHandler)(Some(error_handler));
            for (name, value) in [
                ("GDAL_DATA", root.join("data").to_string_lossy().into_owned()),
                ("PROJ_DATA", root.join("proj").to_string_lossy().into_owned()),
                ("PROJ_LIB", root.join("proj").to_string_lossy().into_owned()),
                ("PROJ_NETWORK", "OFF".into()), ("PROJ_ONLY_BEST_DEFAULT", "YES".into()),
                ("GDAL_DRIVER_PATH", "disable".into()), ("GDAL_PAM_ENABLED", "NO".into()),
                ("CPL_VSIL_CURL_ALLOWED_EXTENSIONS", "".into()),
            ] { (api.CPLSetConfigOption)(cstring(name)?.as_ptr(), cstring(&value)?.as_ptr()); }
            let proj_path = cstring(&root.join("proj").to_string_lossy())?;
            let proj_paths = [proj_path.as_ptr(), ptr::null()];
            (api.OSRSetPROJSearchPaths)(proj_paths.as_ptr());
            (api.OSRSetPROJEnableNetwork)(0);
            (api.RegisterOGROpenFileGDB)();
            #[cfg(not(target_os = "emscripten"))]
            if let Some(ref gpkg) = api.gpkg {
                (gpkg.RegisterOGRGeoPackage)();
            }
        }
        check_errors()?;
        Ok(api)
    }
    fn groups(&self, dataset: Handle) -> Result<HashMap<String, String>, String> {
        unsafe fn names(api: &Gdal, list: *mut *mut c_char) -> Result<Vec<String>, String> {
            let mut names = Vec::new();
            if !list.is_null() {
                for i in 0..=2048 {
                    let pointer = *list.add(i);
                    if pointer.is_null() { break; }
                    if i == 2048 { (api.CSLDestroy)(list); return Err("GDB_CATALOG_LIMIT: too many groups or layers".into()); }
                    names.push(text(pointer));
                }
                (api.CSLDestroy)(list);
            }
            Ok(names)
        }
        unsafe fn recurse(api: &Gdal, group: Handle, path: &str, result: &mut HashMap<String, String>, depth: usize) -> Result<(), String> {
            if depth > 8 || result.len() > 2048 { return Err("GDB_CATALOG_LIMIT: group hierarchy exceeds budget".into()); }
            for name in names(api, (api.GDALGroupGetVectorLayerNames)(group, ptr::null()))? { if !path.is_empty() { result.insert(name, path.to_owned()); } }
            for name in names(api, (api.GDALGroupGetGroupNames)(group, ptr::null()))? {
                let child = (api.GDALGroupOpenGroup)(group, cstring(&name)?.as_ptr(), ptr::null());
                if child.is_null() { return Err("GDB_CATALOG_INVALID: cannot read feature dataset".into()); }
                let next = if path.is_empty() { name } else { format!("{path}/{name}") };
                let read = recurse(api, child, &next, result, depth + 1);
                (api.GDALGroupRelease)(child);
                read?;
            }
            Ok(())
        }
        let root = unsafe { (self.GDALDatasetGetRootGroup)(dataset) };
        let mut result = HashMap::new();
        if !root.is_null() {
            let read = unsafe { recurse(self, root, "", &mut result, 0) };
            unsafe { (self.GDALGroupRelease)(root); }
            read?;
        }
        Ok(result)
    }
}

struct Dataset<'a> { api: &'a Gdal, handle: Handle }
impl Dataset<'_> {
    #[cfg(not(target_os = "emscripten"))]
    fn close(mut self) -> Result<(), String> {
        if !self.handle.is_null() {
            let handle = std::mem::replace(&mut self.handle, ptr::null_mut());
            let code = unsafe { (self.api.GDALClose)(handle) };
            if code != 0 {
                return check_errors().and(Err("GPKG_CLOSE_FAILED: failed to flush and close dataset".into()));
            }
        }
        check_errors()
    }
}
impl Drop for Dataset<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.GDALClose)(self.handle); }
        }
    }
}
struct Feature<'a> { api: &'a Gdal, handle: Handle }
impl Drop for Feature<'_> { fn drop(&mut self) { unsafe { (self.api.OGR_F_Destroy)(self.handle); } } }
struct SpatialRef<'a> { api: &'a Gdal, handle: Handle }
impl Drop for SpatialRef<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.OSRDestroySpatialReference)(self.handle); }
        }
    }
}
struct CoordTransform<'a> { api: &'a Gdal, handle: Handle }
impl CoordTransform<'_> {
    #[cfg(not(target_os = "emscripten"))]
    fn into_raw(mut self) -> Handle {
        std::mem::replace(&mut self.handle, ptr::null_mut())
    }
}
impl Drop for CoordTransform<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.OCTDestroyCoordinateTransformation)(self.handle); }
        }
    }
}
struct Transformation<'a> { api: &'a Gdal, source: Handle, target: Handle, forward: Handle, inverse: Handle, approximate: bool }
impl Drop for Transformation<'_> {
    fn drop(&mut self) { unsafe {
        if !self.forward.is_null() { (self.api.OCTDestroyCoordinateTransformation)(self.forward); }
        if !self.inverse.is_null() { (self.api.OCTDestroyCoordinateTransformation)(self.inverse); }
        (self.api.OSRDestroySpatialReference)(self.source); (self.api.OSRDestroySpatialReference)(self.target);
    } }
}
fn authority(api: &Gdal, srs: Handle) -> String {
    if srs.is_null() { return "Unknown".into(); }
    unsafe { let name = text((api.OSRGetAuthorityName)(srs, ptr::null())); let code = text((api.OSRGetAuthorityCode)(srs, ptr::null())); if name.is_empty() || code.is_empty() { "Custom CRS".into() } else { format!("{name}:{code}") } }
}
fn source_srs(api: &Gdal, layer: Handle) -> Result<(String, String, bool), String> {
    unsafe {
        let srs = (api.OGR_L_GetSpatialRef)(layer);
        if srs.is_null() { return Ok(("Unknown".into(), String::new(), false)); }
        let mut output = ptr::null_mut();
        if (api.OSRExportToWkt)(srs, &mut output) != 0 { return Err("GDB_CRS_INVALID: cannot read source CRS".into()); }
        let wkt = text(output); (api.VSIFree)(output.cast());
        let geog = (api.OSRCloneGeogCS)(srs);
        let cgcs = !geog.is_null() && authority(api, geog) == "EPSG:4490";
        if !geog.is_null() { (api.OSRDestroySpatialReference)(geog); }
        Ok((authority(api, srs), wkt, cgcs))
    }
}
impl<'a> Transformation<'a> {
    fn new(api: &'a Gdal, layer: Handle, allow_approximate: bool) -> Result<Self, String> {
        unsafe {
            let original = (api.OGR_L_GetSpatialRef)(layer);
            if original.is_null() { return Err("GDB_CRS_UNKNOWN: source CRS is missing; convert externally using a verified CRS".into()); }
            if (api.OSRIsCompound)(original) != 0 || ((api.OSRIsGeographic)(original) == 0 && (api.OSRIsProjected)(original) == 0) { return Err("GDB_CRS_UNSUPPORTED: only geographic/projected horizontal CRS is supported".into()); }
            let (_, _, cgcs) = source_srs(api, layer)?;
            let source = (api.OSRClone)(original);
            let target = (api.OSRNewSpatialReference)(ptr::null());
            if source.is_null() || target.is_null() {
                if !source.is_null() { (api.OSRDestroySpatialReference)(source); }
                if !target.is_null() { (api.OSRDestroySpatialReference)(target); }
                return Err("GDB_CRS_INVALID: cannot allocate coordinate system".into());
            }
            let mut result = Self { api, source, target, forward: ptr::null_mut(), inverse: ptr::null_mut(), approximate: cgcs && allow_approximate };
            if (api.OSRImportFromEPSG)(target, if result.approximate { 4490 } else { 4326 }) != 0 { return Err("GDB_CRS_INVALID: bundled PROJ cannot initialize target CRS".into()); }
            (api.OSRSetAxisMappingStrategy)(source, 0); (api.OSRSetAxisMappingStrategy)(target, 0);
            let options = (api.OCTNewCoordinateTransformationOptions)();
            if options.is_null() { return Err("GDB_CRS_INVALID: cannot allocate conversion options".into()); }
            let configured = (api.OCTCoordinateTransformationOptionsSetBallparkAllowed)(options, 0) != 0 && (api.OCTCoordinateTransformationOptionsSetOnlyBest)(options, true) != 0;
            if configured { result.forward = (api.OCTNewCoordinateTransformationEx)(source, target, options); result.inverse = (api.OCTNewCoordinateTransformationEx)(target, source, options); }
            (api.OCTDestroyCoordinateTransformationOptions)(options);
            if result.forward.is_null() || result.inverse.is_null() {
                clear_errors();
                return Err(if cgcs && !allow_approximate { "GDB_CRS_APPROXIMATION_REQUIRED: no exact CGCS2000 to WGS84 operation is available; explicitly allow approximate datum conversion for non-survey use or pre-convert externally" } else { "GDB_CRS_TRANSFORM_UNAVAILABLE: best non-ballpark coordinate operation is unavailable, possibly due to missing grid data" }.into());
            }
            check_errors()?;
            Ok(result)
        }
    }
    fn transform_batch(&self, xs: &mut [f64], ys: &mut [f64]) -> Result<(), String> {
        debug_assert_eq!(xs.len(), ys.len());
        const CHUNK: usize = 4096;
        for (xc, yc) in xs.chunks_mut(CHUNK).zip(ys.chunks_mut(CHUNK)) {
            for (&x, &y) in xc.iter().zip(yc.iter()) {
                if !x.is_finite() || !y.is_finite() {
                    return Err("GDB_COORDINATE_INVALID: non-finite source coordinate".into());
                }
            }
            if unsafe {
                (self.api.OCTTransform)(
                    self.forward,
                    xc.len() as c_int,
                    xc.as_mut_ptr(),
                    yc.as_mut_ptr(),
                    ptr::null_mut(),
                )
            } == 0
            {
                return Err("GDB_CRS_TRANSFORM_FAILED: source coordinate cannot be converted reliably to WGS84".into());
            }
            for (&x, &y) in xc.iter().zip(yc.iter()) {
                if !x.is_finite()
                    || !y.is_finite()
                    || !(-180.0..=180.0).contains(&x)
                    || !(-90.0..=90.0).contains(&y)
                {
                    return Err("GDB_CRS_TRANSFORM_FAILED: source coordinate cannot be converted reliably to WGS84".into());
                }
            }
        }
        Ok(())
    }
    fn filter(&self, layer: Handle, bounds: [f64; 4]) -> Result<(), String> {
        let [mut west, mut south, mut east, mut north] = [0.0; 4];
        let ok = unsafe { (self.api.OCTTransformBounds)(self.inverse, bounds[0], bounds[1], bounds[2], bounds[3], &mut west, &mut south, &mut east, &mut north, 41) };
        if ok == 0 || ![west, south, east, north].iter().all(|n| n.is_finite()) || west > east || south > north { return Err("GDB_BOUNDS_TRANSFORM_FAILED: cannot transform selected WGS84 bounds".into()); }
        unsafe { (self.api.OGR_L_SetSpatialFilterRect)(layer, west, south, east, north); }
        Ok(())
    }
}

fn geometry_kind(value: c_int) -> (u32, bool) {
    let value = value as u32; let code = value & 0x7fff_ffff;
    (code % 1000, code / 1000 >= 2)
}
fn geometry_name(value: c_int) -> String {
    let (base, measured) = geometry_kind(value);
    let base = match base { 0 => "Unknown", 1 => "Point", 2 => "LineString", 3 => "Polygon", 4 => "MultiPoint", 5 => "MultiLineString", 6 => "MultiPolygon", 7 => "GeometryCollection", 100 => "None", _ => "Unsupported" };
    format!("{base}{}{}", if value as u32 & 0x8000_0000 != 0 || ((value as u32 & 0x7fff_ffff) / 1000) % 2 == 1 { " Z" } else { "" }, if measured { " M" } else { "" })
}
#[derive(Clone)]
struct Field { name: String, index: c_int, kind: c_int, subtype: c_int, metadata: Value }
fn fields(api: &Gdal, dataset: Handle, layer: Handle) -> Result<Vec<Field>, String> {
    unsafe {
        let defn = (api.OGR_L_GetLayerDefn)(layer);
        let count = (api.OGR_FD_GetFieldCount)(defn);
        if !(0..=1023).contains(&count) { return Err("GDB_FIELD_LIMIT: layer exceeds 1024 fields including OID".into()); }
        let mut result = Vec::new(); let mut seen = HashSet::new();
        let oid = text((api.OGR_L_GetFIDColumn)(layer));
        if !oid.is_empty() { seen.insert(oid.clone()); result.push(Field { name: oid.clone(), index: -1, kind: 12, subtype: 0, metadata: json!({"name":oid,"type":"Integer64 (OID)","nullable":false}) }); }
        for index in 0..count {
            let field = (api.OGR_FD_GetFieldDefn)(defn, index);
            let name = text((api.OGR_Fld_GetNameRef)(field));
            if name.is_empty() || name.len() > 4096 || !seen.insert(name.clone()) { return Err("GDB_FIELD_INVALID: duplicate or invalid field name".into()); }
            let kind = (api.OGR_Fld_GetType)(field);
            let subtype = (api.OGR_Fld_GetSubType)(field);
            let field_type = if subtype == 1 { "Integer (Boolean)".into() } else if subtype == 5 { "String (UUID)".into() } else { text((api.OGR_GetFieldTypeName)(kind)) };
            let mut metadata = json!({"name":name,"type":field_type,"nullable":(api.OGR_Fld_IsNullable)(field) != 0});
            let alias = text((api.OGR_Fld_GetAlternativeNameRef)(field));
            if !alias.is_empty() { metadata["alias"] = json!(alias); }
            let domain = text((api.OGR_Fld_GetDomainName)(field));
            if !domain.is_empty() {
                let handle = (api.GDALDatasetGetFieldDomain)(dataset, cstring(&domain)?.as_ptr());
                let domain = if handle.is_null() { domain } else { json!({"name":domain,"description":text((api.OGR_FldDomain_GetDescription)(handle)),"type":(api.OGR_FldDomain_GetDomainType)(handle),"values":"Original encoded values retained"}).to_string() };
                if domain.len() > MAX_FIELD_BYTES { return Err("GDB_FIELD_LIMIT: domain metadata exceeds 1 MiB".into()); }
                metadata["domain"] = json!(domain);
            }
            result.push(Field { name, index, kind, subtype, metadata });
        }
        Ok(result)
    }
}
fn supported_field(kind: c_int) -> bool { matches!(kind, 0 | 2 | 4 | 9 | 10 | 11 | 12) }

struct Budget { coordinates: usize, feature_coordinates: usize }
impl Budget {
    fn add(&mut self, count: usize) -> Result<(), String> {
        self.coordinates = self.coordinates.checked_add(count).ok_or("GDB_COORDINATE_LIMIT")?;
        self.feature_coordinates = self.feature_coordinates.checked_add(count).ok_or("GDB_COORDINATE_LIMIT")?;
        if self.coordinates > MAX_COORDS || self.feature_coordinates > MAX_FEATURE_COORDS { return Err("GDB_COORDINATE_LIMIT: exceeds 1000000 positions per feature or 2000000 total".into()); }
        Ok(())
    }
}
unsafe fn read_point_sequence(
    api: &Gdal,
    handle: Handle,
    count: c_int,
    z: bool,
    transform: &Transformation<'_>,
) -> Result<Vec<Value>, String> {
    let n = count as usize;
    let mut xs = Vec::with_capacity(n);
    let mut ys = Vec::with_capacity(n);
    let mut zs = if z { Vec::with_capacity(n) } else { Vec::new() };
    for i in 0..count {
        xs.push((api.OGR_G_GetX)(handle, i));
        ys.push((api.OGR_G_GetY)(handle, i));
        if z {
            let zv = (api.OGR_G_GetZ)(handle, i);
            if !zv.is_finite() {
                return Err("GDB_COORDINATE_INVALID: non-finite elevation".into());
            }
            zs.push(zv);
        }
    }
    transform.transform_batch(&mut xs, &mut ys)?;
    let mut positions = Vec::with_capacity(n);
    if z {
        for i in 0..n {
            positions.push(Value::Array(vec![json!(xs[i]), json!(ys[i]), json!(zs[i])]));
        }
    } else {
        for i in 0..n {
            positions.push(Value::Array(vec![json!(xs[i]), json!(ys[i])]));
        }
    }
    Ok(positions)
}
fn geometry(api: &Gdal, handle: Handle, transform: &Transformation<'_>, budget: &mut Budget) -> Result<Value, String> {
    if handle.is_null() { return Ok(Value::Null); }
    unsafe {
        let (kind, measured) = geometry_kind((api.OGR_G_GetGeometryType)(handle));
        if measured || (api.OGR_G_IsMeasured)(handle) != 0 || !(1..=6).contains(&kind) { return Err("GDB_GEOMETRY_UNSUPPORTED: M/ZM, curves, collections and special geometries are not supported".into()); }
        if (api.OGR_G_IsEmpty)(handle) != 0 { return Err("GDB_GEOMETRY_UNSUPPORTED: empty non-null geometry cannot be represented faithfully".into()); }
        let z = (api.OGR_G_Is3D)(handle) != 0;
        let coordinates = match kind {
            1 | 2 => {
                let count = (api.OGR_G_GetPointCount)(handle);
                if count < 0 || kind == 1 && count != 1 { return Err("GDB_GEOMETRY_INVALID: invalid point count".into()); }
                budget.add(count as usize)?;
                let mut positions = read_point_sequence(api, handle, count, z, transform)?;
                if kind == 1 { positions.remove(0) } else { Value::Array(positions) }
            }
            4 => {
                let count = (api.OGR_G_GetGeometryCount)(handle);
                if count < 0 || count as usize > MAX_FEATURE_COORDS { return Err("GDB_GEOMETRY_LIMIT: too many geometry parts".into()); }
                let n = count as usize;
                let mut xs = Vec::with_capacity(n);
                let mut ys = Vec::with_capacity(n);
                let mut zs = if z { Vec::with_capacity(n) } else { Vec::new() };
                for i in 0..count {
                    let child = (api.OGR_G_GetGeometryRef)(handle, i);
                    if child.is_null() { return Err("GDB_GEOMETRY_INVALID: missing geometry part".into()); }
                    let (child_kind, child_measured) = geometry_kind((api.OGR_G_GetGeometryType)(child));
                    if child_kind != 1 || child_measured || (api.OGR_G_IsMeasured)(child) != 0 || ((api.OGR_G_Is3D)(child) != 0) != z {
                        return Err("GDB_GEOMETRY_INVALID: inconsistent multi-geometry type or coordinate dimensions".into());
                    }
                    if (api.OGR_G_IsEmpty)(child) != 0 {
                        return Err("GDB_GEOMETRY_UNSUPPORTED: empty non-null geometry cannot be represented faithfully".into());
                    }
                    if (api.OGR_G_GetPointCount)(child) != 1 {
                        return Err("GDB_GEOMETRY_INVALID: invalid point count".into());
                    }
                    budget.add(1)?;
                    xs.push((api.OGR_G_GetX)(child, 0));
                    ys.push((api.OGR_G_GetY)(child, 0));
                    if z {
                        let zv = (api.OGR_G_GetZ)(child, 0);
                        if !zv.is_finite() { return Err("GDB_COORDINATE_INVALID: non-finite elevation".into()); }
                        zs.push(zv);
                    }
                }
                transform.transform_batch(&mut xs, &mut ys)?;
                let mut parts = Vec::with_capacity(n);
                if z {
                    for i in 0..n {
                        parts.push(Value::Array(vec![json!(xs[i]), json!(ys[i]), json!(zs[i])]));
                    }
                } else {
                    for i in 0..n {
                        parts.push(Value::Array(vec![json!(xs[i]), json!(ys[i])]));
                    }
                }
                Value::Array(parts)
            }
            3 | 5 | 6 => {
                let count = (api.OGR_G_GetGeometryCount)(handle);
                if count < 0 || count as usize > MAX_FEATURE_COORDS { return Err("GDB_GEOMETRY_LIMIT: too many geometry parts".into()); }
                let mut parts = Vec::with_capacity(count as usize);
                for i in 0..count {
                    let child = (api.OGR_G_GetGeometryRef)(handle, i);
                    if child.is_null() { return Err("GDB_GEOMETRY_INVALID: missing geometry part".into()); }
                    if kind != 3 {
                        let (child_kind, child_measured) = geometry_kind((api.OGR_G_GetGeometryType)(child));
                        let expected = if kind == 5 { 2 } else { 3 };
                        if child_kind != expected || child_measured || ((api.OGR_G_Is3D)(child) != 0) != z {
                            return Err("GDB_GEOMETRY_INVALID: inconsistent multi-geometry type or coordinate dimensions".into());
                        }
                    }
                    if kind == 3 {
                        // LinearRing is a LineString in the C API; avoid relying on its type ID.
                        let count = (api.OGR_G_GetPointCount)(child);
                        if count < 4 { return Err("GDB_GEOMETRY_INVALID: polygon ring has fewer than four positions".into()); }
                        budget.add(count as usize)?;
                        let ring = read_point_sequence(api, child, count, z, transform)?;
                        if ring.first() != ring.last() { return Err("GDB_GEOMETRY_INVALID: polygon ring is not closed".into()); }
                        parts.push(Value::Array(ring));
                    } else { parts.push(geometry(api, child, transform, budget)?["coordinates"].take()); }
                }
                Value::Array(parts)
            }
            _ => unreachable!(),
        };
        Ok(json!({"type":match kind { 1=>"Point",2=>"LineString",3=>"Polygon",4=>"MultiPoint",5=>"MultiLineString",_=>"MultiPolygon" },"coordinates":coordinates}))
    }
}

fn geometry_intersects_bounds(value: &Value, bounds: [f64; 4]) -> bool {
    if value.is_null() { return false; }
    fn collect(value: &Value, envelope: &mut [f64; 4]) {
        if let Some(items) = value.as_array() {
            if items.first().is_some_and(Value::is_number) {
                if let (Some(x), Some(y)) = (items.first().and_then(Value::as_f64), items.get(1).and_then(Value::as_f64)) { envelope[0] = envelope[0].min(x); envelope[1] = envelope[1].min(y); envelope[2] = envelope[2].max(x); envelope[3] = envelope[3].max(y); }
            } else { for child in items { collect(child, envelope); } }
        }
    }
    let mut envelope = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    collect(&value["coordinates"], &mut envelope);
    envelope[0] <= bounds[2] && envelope[2] >= bounds[0] && envelope[1] <= bounds[3] && envelope[3] >= bounds[1]
}

struct SizeCounter { bytes: usize, limit: usize }
impl io::Write for SizeCounter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> { self.bytes = self.bytes.saturating_add(bytes.len()); if self.bytes > self.limit { Err(io::Error::other("GDB_OUTPUT_LIMIT")) } else { Ok(bytes.len()) } }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
fn json_size(value: &Value, limit: usize) -> Result<usize, String> {
    let mut counter = SizeCounter { bytes: 0, limit };
    serde_json::to_writer(&mut counter, value).map_err(|_| "GDB_OUTPUT_LIMIT: result exceeds 100 MiB")?;
    Ok(counter.bytes)
}
fn integer_value(value: i64) -> Value { if (-9_007_199_254_740_991..=9_007_199_254_740_991).contains(&value) { json!(value) } else { json!(value.to_string()) } }

fn read_layer(api: &Gdal, dataset: Handle, layer: Handle, request: &Value, is_gpkg: bool) -> Result<Value, String> {
    let (declared_geometry, declared_measured) = geometry_kind(unsafe { (api.OGR_L_GetGeomType)(layer) });
    let valid_declared = if is_gpkg {
        !declared_measured && (declared_geometry == 0 || (1..=6).contains(&declared_geometry))
    } else {
        !declared_measured && (1..=6).contains(&declared_geometry)
    };
    if !valid_declared {
        return Err("GDB_GEOMETRY_UNSUPPORTED: non-spatial, M/ZM, curves, collections and special geometry layers cannot be imported".into());
    }
    let limit = request["limit"].as_u64().unwrap_or(10_000);
    let limit = u32::try_from(limit).map_err(|_| "GDB_LIMIT_INVALID")?;
    let selected = request.get("fields").filter(|v| !v.is_null()).map(|v| serde_json::from_value::<Vec<String>>(v.clone()).map_err(|_| "GDB_FIELDS_INVALID")).transpose()?;
    let bounds = request.get("bounds").filter(|v| !v.is_null()).map(|v| serde_json::from_value::<[f64; 4]>(v.clone()).map_err(|_| "GDB_BOUNDS_INVALID")).transpose()?;
    crate::gdb_contract::validate_read(limit, selected.as_deref(), bounds)?;
    let all_fields = fields(api, dataset, layer)?;
    let selection: HashSet<_> = selected.as_ref().map(|s| s.iter().map(String::as_str).collect()).unwrap_or_else(|| all_fields.iter().map(|f| f.name.as_str()).collect());
    if selection.iter().any(|name| !all_fields.iter().any(|f| f.name == *name)) { return Err("GDB_FIELDS_INVALID: selected field does not exist".into()); }
    let chosen: Vec<_> = all_fields.iter().filter(|f| selection.contains(f.name.as_str())).collect();
    if chosen.iter().any(|f| !supported_field(f.kind)) { return Err("GDB_FIELD_UNSUPPORTED: deselect binary/list/unsupported fields before reading".into()); }
    let ignored = all_fields.iter().filter(|f| f.index >= 0 && !selection.contains(f.name.as_str())).map(|f| cstring(&f.name)).collect::<Result<Vec<_>, _>>()?;
    let ignored_pointers: Vec<_> = ignored.iter().map(|s| s.as_ptr()).chain(Some(ptr::null())).collect();
    unsafe { if (api.OGR_L_SetIgnoredFields)(layer, ignored_pointers.as_ptr()) != 0 { return Err("GDB_FIELDS_INVALID: driver could not apply field selection".into()); } }
    let (source_crs, source_wkt, _) = source_srs(api, layer)?;
    let transform = Transformation::new(api, layer, request["allowApproximateDatum"].as_bool().unwrap_or(false))?;
    if let Some(bounds) = bounds { transform.filter(layer, bounds)?; }
    unsafe { (api.OGR_L_ResetReading)(layer); }
    let mut output = Vec::new(); let mut truncated = false; let mut bytes = 0usize; let mut feature_ids = HashSet::new();
    let mut budget = Budget { coordinates: 0, feature_coordinates: 0 };
    loop {
        let handle = unsafe { (api.OGR_L_GetNextFeature)(layer) };
        if handle.is_null() { break; }
        let feature = Feature { api, handle };
        check_errors()?;
        // Without a post-transform range check, existence of the extra record is
        // sufficient. Do not parse a geometry that is outside the requested prefix.
        if bounds.is_none() && output.len() >= limit as usize { truncated = true; break; }
        let mut candidate_budget = Budget { coordinates: 0, feature_coordinates: 0 };
        let shape = geometry(api, unsafe { (api.OGR_F_GetGeometryRef)(handle) }, &transform, &mut candidate_budget)?;
        if bounds.is_some_and(|b| !geometry_intersects_bounds(&shape, b)) { continue; }
        if output.len() >= limit as usize { truncated = true; break; }
        // Range-filtered candidates and the limit+1 probe do not consume the
        // output coordinate budget; an individual candidate still has a bound.
        budget.feature_coordinates = 0;
        budget.add(candidate_budget.feature_coordinates)?;
        let fid = unsafe { (api.OGR_F_GetFID)(handle) };
        if fid < 0 { return Err("GDB_IDENTITY_UNSUPPORTED: driver did not provide a faithful feature identifier".into()); }
        if !feature_ids.insert(fid) { return Err("GDB_IDENTITY_UNSUPPORTED: duplicate feature identifier returned by driver".into()); }
        let mut properties = Map::new();
        for field in &chosen {
            let value = unsafe {
                if field.index < 0 { json!(fid.to_string()) }
                else if (api.OGR_F_IsFieldSetAndNotNull)(handle, field.index) == 0 { Value::Null }
                else { match field.kind {
                    0 if field.subtype == 1 => { let value = (api.OGR_F_GetFieldAsInteger64)(handle, field.index); if value != 0 && value != 1 { return Err("GDB_FIELD_INVALID: invalid Boolean value".into()); } json!(value == 1) },
                    0 | 12 => integer_value((api.OGR_F_GetFieldAsInteger64)(handle, field.index)),
                    2 => { let value = (api.OGR_F_GetFieldAsDouble)(handle, field.index); if !value.is_finite() { return Err("GDB_FIELD_INVALID: non-finite numeric attribute".into()); } json!(value) }
                    4 | 9 | 10 | 11 => { let value = text((api.OGR_F_GetFieldAsString)(handle, field.index)); if value.len() > MAX_FIELD_BYTES { return Err("GDB_FIELD_LIMIT: attribute exceeds 1 MiB".into()); } json!(value) }
                    _ => return Err("GDB_FIELD_UNSUPPORTED: unsupported selected field type".into()),
                } }
            };
            properties.insert(field.name.clone(), value);
        }
        let id_prefix = if is_gpkg { "gpkg" } else { "gdb" };
        let result = json!({"id":format!("{id_prefix}-{fid}"),"sourceFeatureId":fid.to_string(),"geometry":shape,"properties":properties});
        bytes = bytes.saturating_add(json_size(&result, MAX_RESULT.saturating_sub(bytes))? + 1);
        if bytes > MAX_RESULT - 1024 * 1024 { return Err("GDB_OUTPUT_LIMIT: selected data leaves insufficient room for result metadata".into()); }
        output.push(result);
        drop(feature);
    }
    check_errors()?;
    let mut warnings = vec!["Only selected features and fields are loaded; exports contain this snapshot, not the complete geodatabase.".to_string()];
    if truncated { warnings.push(format!("Read limit {limit} reached; this is a partial layer.")); }
    if transform.approximate { warnings.push("Explicit approximate CGCS2000/WGS84 datum conversion: XY only, not suitable for surveying; Z is retained without vertical datum conversion.".into()); }
    else { warnings.push("XY transformed to WGS84; Z is retained without vertical datum conversion.".into()); }
    let description = if transform.approximate { "CGCS2000 projection to EPSG:4490; explicitly approved approximate datum identity to WGS84; traditional GIS XY axis order; original Z retained; not for surveying" } else { "GDAL/PROJ best available non-ballpark operation to EPSG:4326; traditional GIS XY axis order; original Z retained; no vertical datum conversion" };
    let result = json!({"loadedCount":output.len(),"features":output,"sourceCrs":source_crs,"sourceCrsWkt":source_wkt,"fields":chosen.iter().map(|f| &f.metadata).collect::<Vec<_>>(),"geometryType":geometry_name(unsafe { (api.OGR_L_GetGeomType)(layer) }),"warnings":warnings,"truncated":truncated,"readLimit":limit,"bounds":bounds,"sourceFingerprint":"worker-readonly","transformation":description});
    json_size(&result, MAX_RESULT - 1024)?;
    Ok(result)
}

fn dataset_path(source: &Path) -> Result<String, String> {
    let path = source.to_string_lossy().replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path).to_owned();
    if source.is_dir() { return Ok(path); }
    if path.contains(['{', '}']) { return Err("GDB_ZIP_INVALID: ZIP path contains unsupported virtual-filesystem delimiters".into()); }
    let mut archive = zip::ZipArchive::new(fs::File::open(source).map_err(|_| "GDB_SOURCE_MISSING")?).map_err(|_| "GDB_ZIP_INVALID: cannot read ZIP directory")?;
    if archive.len() > 10000 { return Err("GDB_ZIP_LIMIT: ZIP contains too many members".into()); }
    let mut roots = HashSet::new(); let mut bytes = 0u64;
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|_| "GDB_ZIP_INVALID: cannot inspect ZIP member")?;
        let name = entry.name().replace('\\', "/");
        if entry.enclosed_name().is_none() || name.starts_with('/') || name.split('/').any(|p| p == ".." || p.contains(':')) || entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) { return Err("GDB_ZIP_INVALID: unsafe member path".into()); }
        bytes = bytes.saturating_add(entry.size());
        if bytes > MAX_ZIP_UNCOMPRESSED { return Err(format!("GDB_ZIP_LIMIT: ZIP exceeds {} MiB uncompressed budget", MAX_ZIP_UNCOMPRESSED / 1024 / 1024)); }
        if let Some(root) = name.split('/').next().filter(|s| s.to_lowercase().ends_with(".gdb")) { roots.insert(root.to_owned()); }
        else if !name.trim_end_matches('/').is_empty() { return Err("GDB_ZIP_INVALID: expected a single top-level .gdb directory".into()); }
    }
    if roots.len() != 1 { return Err("GDB_ZIP_INVALID: expected a single top-level .gdb directory".into()); }
    Ok(format!("/vsizip/{{{path}}}/{}", roots.into_iter().next().unwrap()))
}

static GDAL_SESSION: Mutex<Option<(PathBuf, Gdal)>> = Mutex::new(None);

fn with_gdal<T>(runtime_root: &Path, f: impl FnOnce(&Gdal) -> Result<T, String>) -> Result<T, String> {
    let mut guard = GDAL_SESSION.lock().unwrap_or_else(|e| e.into_inner());
    let needs_load = guard.as_ref().is_none_or(|(cached_root, _)| cached_root != runtime_root);
    if needs_load {
        let loaded = Gdal::load(runtime_root)?;
        *guard = Some((runtime_root.to_path_buf(), loaded));
    }
    let (_, api) = guard.as_ref().expect("GDAL session initialized");
    clear_errors();
    f(api)
}

fn validate_crs_input(input: &str) -> Result<&str, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > 65_536 {
        return Err("CRS_INVALID: CRS definition is empty or exceeds 64 KiB".into());
    }
    if trimmed.contains('\0') {
        return Err("CRS_INVALID: CRS definition contains embedded NUL".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    let looks_like_drive_path = trimmed.len() >= 3
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
        && matches!(trimmed.as_bytes()[2], b'\\' | b'/');
    if lower.contains("://")
        || lower.starts_with("/vsi")
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || looks_like_drive_path
    {
        return Err("CRS_INVALID: external URLs and filesystem paths are not allowed as CRS definitions".into());
    }
    if !trimmed.contains('[') && !trimmed.starts_with('+') && !trimmed.contains(':') && Path::new(trimmed).exists() {
        return Err("CRS_INVALID: local file paths are not allowed as CRS definitions".into());
    }
    Ok(trimmed)
}

fn parse_srs<'a>(api: &'a Gdal, input: &str) -> Result<SpatialRef<'a>, String> {
    let trimmed = validate_crs_input(input)?;
    let raw = cstring(trimmed)?;
    let handle = unsafe { (api.OSRNewSpatialReference)(ptr::null()) };
    if handle.is_null() {
        return Err("CRS_INVALID: cannot allocate spatial reference".into());
    }
    let srs = SpatialRef { api, handle };
    clear_errors();
    let code = unsafe { (api.OSRSetFromUserInput)(srs.handle, raw.as_ptr()) };
    if code != 0 {
        clear_errors();
        return Err(format!("CRS_INVALID: unrecognized CRS definition '{trimmed}'"));
    }
    unsafe { (api.OSRSetAxisMappingStrategy)(srs.handle, 0); }
    clear_errors();
    Ok(srs)
}

fn crs_identify(api: &Gdal, request: &Value) -> Result<Value, String> {
    let input = request
        .get("crs")
        .and_then(Value::as_str)
        .ok_or("CRS_REQUEST_INVALID: missing 'crs' string")?;
    let srs = parse_srs(api, input)?;
    unsafe {
        let _ = (api.OSRAutoIdentifyEPSG)(srs.handle);
        clear_errors();
        let auth_name = text((api.OSRGetAuthorityName)(srs.handle, ptr::null()));
        let auth_code = text((api.OSRGetAuthorityCode)(srs.handle, ptr::null()));
        let authority = if !auth_name.is_empty() && !auth_code.is_empty() {
            Some(format!("{auth_name}:{auth_code}"))
        } else {
            None
        };
        let mut wkt_ptr = ptr::null_mut();
        if (api.OSRExportToWkt)(srs.handle, &mut wkt_ptr) != 0 {
            clear_errors();
            return Err("CRS_INVALID: cannot export spatial reference to WKT".into());
        }
        let wkt = text(wkt_ptr);
        (api.VSIFree)(wkt_ptr.cast());
        let is_geographic = (api.OSRIsGeographic)(srs.handle) != 0;
        let is_projected = (api.OSRIsProjected)(srs.handle) != 0;
        let is_compound = (api.OSRIsCompound)(srs.handle) != 0;
        Ok(json!({
            "authority": authority,
            "wkt": wkt,
            "isGeographic": is_geographic,
            "isProjected": is_projected,
            "isCompound": is_compound,
        }))
    }
}

fn collect_geojson_xy(
    coords: &Value,
    xs: &mut Vec<f64>,
    ys: &mut Vec<f64>,
    budget: &mut Budget,
) -> Result<(), String> {
    let Some(items) = coords.as_array() else {
        return Err("CRS_GEOMETRY_INVALID: coordinates must be an array".into());
    };
    if items.is_empty() {
        return Ok(());
    }
    if items[0].is_number() {
        if items.len() < 2 {
            return Err("CRS_COORDINATE_INVALID: position requires at least [x, y]".into());
        }
        if items.len() > 3 {
            return Err("CRS_GEOMETRY_UNSUPPORTED: M/ZM 4D coordinates are not supported".into());
        }
        let x = items[0].as_f64().ok_or("CRS_COORDINATE_INVALID: invalid x coordinate")?;
        let y = items[1].as_f64().ok_or("CRS_COORDINATE_INVALID: invalid y coordinate")?;
        if !x.is_finite() || !y.is_finite() {
            return Err("CRS_COORDINATE_INVALID: non-finite XY coordinate".into());
        }
        if let Some(z_val) = items.get(2) {
            let z = z_val.as_f64().ok_or("CRS_COORDINATE_INVALID: invalid Z elevation")?;
            if !z.is_finite() {
                return Err("CRS_COORDINATE_INVALID: non-finite Z elevation".into());
            }
        }
        budget.add(1)?;
        xs.push(x);
        ys.push(y);
    } else {
        for child in items {
            collect_geojson_xy(child, xs, ys, budget)?;
        }
    }
    Ok(())
}

fn write_back_geojson_xy(
    coords: &mut Value,
    xs: &[f64],
    ys: &[f64],
    cursor: &mut usize,
) -> Result<(), String> {
    let Some(items) = coords.as_array_mut() else {
        return Err("CRS_GEOMETRY_INVALID: coordinates must be an array".into());
    };
    if items.is_empty() {
        return Ok(());
    }
    if items[0].is_number() {
        let idx = *cursor;
        *cursor += 1;
        let x = *xs.get(idx).ok_or("CRS_TRANSFORM_FAILED: coordinate index mismatch")?;
        let y = *ys.get(idx).ok_or("CRS_TRANSFORM_FAILED: coordinate index mismatch")?;
        items[0] = json!(x);
        items[1] = json!(y);
        // items[2] (Z elevation), if present, is preserved untouched!
    } else {
        for child in items {
            write_back_geojson_xy(child, xs, ys, cursor)?;
        }
    }
    Ok(())
}

fn collect_geometry_xy(
    geom: &Value,
    xs: &mut Vec<f64>,
    ys: &mut Vec<f64>,
    budget: &mut Budget,
) -> Result<(), String> {
    if geom.is_null() {
        return Ok(());
    }
    let Some(gtype) = geom.get("type").and_then(Value::as_str) else {
        return Err("CRS_GEOMETRY_INVALID: missing geometry type".into());
    };
    match gtype {
        "Point" | "LineString" | "Polygon" | "MultiPoint" | "MultiLineString" | "MultiPolygon" => {
            let coords = geom.get("coordinates").ok_or("CRS_GEOMETRY_INVALID: missing coordinates")?;
            collect_geojson_xy(coords, xs, ys, budget)
        }
        "GeometryCollection" => {
            let geoms = geom
                .get("geometries")
                .and_then(Value::as_array)
                .ok_or("CRS_GEOMETRY_INVALID: missing geometries array")?;
            for child in geoms {
                collect_geometry_xy(child, xs, ys, budget)?;
            }
            Ok(())
        }
        _ => Err(format!("CRS_GEOMETRY_UNSUPPORTED: unsupported geometry type '{gtype}'")),
    }
}

fn write_back_geometry_xy(
    geom: &mut Value,
    xs: &[f64],
    ys: &[f64],
    cursor: &mut usize,
) -> Result<(), String> {
    if geom.is_null() {
        return Ok(());
    }
    let gtype = geom.get("type").and_then(Value::as_str).unwrap_or("").to_owned();
    match gtype.as_str() {
        "Point" | "LineString" | "Polygon" | "MultiPoint" | "MultiLineString" | "MultiPolygon" => {
            let coords = geom.get_mut("coordinates").ok_or("CRS_GEOMETRY_INVALID: missing coordinates")?;
            write_back_geojson_xy(coords, xs, ys, cursor)
        }
        "GeometryCollection" => {
            let geoms = geom
                .get_mut("geometries")
                .and_then(Value::as_array_mut)
                .ok_or("CRS_GEOMETRY_INVALID: missing geometries array")?;
            for child in geoms {
                write_back_geometry_xy(child, xs, ys, cursor)?;
            }
            Ok(())
        }
        _ => Err(format!("CRS_GEOMETRY_UNSUPPORTED: unsupported geometry type '{gtype}'")),
    }
}

fn srs_geog_authority(api: &Gdal, srs: Handle) -> Option<String> {
    unsafe {
        let geog = (api.OSRCloneGeogCS)(srs);
        if geog.is_null() {
            return None;
        }
        let auth = authority(api, geog);
        (api.OSRDestroySpatialReference)(geog);
        if auth == "Unknown" || auth == "Custom CRS" {
            None
        } else {
            Some(auth)
        }
    }
}

fn new_exact_transform<'a>(api: &'a Gdal, source: Handle, target: Handle) -> Result<Option<CoordTransform<'a>>, String> {
    unsafe {
        let options = (api.OCTNewCoordinateTransformationOptions)();
        if options.is_null() {
            return Err("CRS_INVALID: cannot allocate coordinate transformation options".into());
        }
        let configured = (api.OCTCoordinateTransformationOptionsSetBallparkAllowed)(options, 0) != 0
            && (api.OCTCoordinateTransformationOptionsSetOnlyBest)(options, true) != 0;
        let handle = if configured {
            (api.OCTNewCoordinateTransformationEx)(source, target, options)
        } else {
            ptr::null_mut()
        };
        (api.OCTDestroyCoordinateTransformationOptions)(options);
        if handle.is_null() {
            clear_errors();
            return Ok(None);
        }
        check_errors()?;
        Ok(Some(CoordTransform { api, handle }))
    }
}

fn epsg_srs<'a>(api: &'a Gdal, code: c_int) -> Result<SpatialRef<'a>, String> {
    let handle = unsafe { (api.OSRNewSpatialReference)(ptr::null()) };
    if handle.is_null() {
        return Err("CRS_INVALID: cannot allocate spatial reference".into());
    }
    let srs = SpatialRef { api, handle };
    if unsafe { (api.OSRImportFromEPSG)(srs.handle, code) } != 0 {
        clear_errors();
        return Err(format!("CRS_INVALID: bundled PROJ cannot initialize EPSG:{code}"));
    }
    unsafe { (api.OSRSetAxisMappingStrategy)(srs.handle, 0); }
    Ok(srs)
}

fn build_crs_transform_stages<'a>(
    api: &'a Gdal,
    from_crs: &str,
    to_crs: &str,
) -> Result<(Vec<CoordTransform<'a>>, bool, bool), String> {
    let source = parse_srs(api, from_crs)?;
    let target = parse_srs(api, to_crs)?;
    let target_is_geog = unsafe {
        if (api.OSRIsCompound)(source.handle) != 0
            || ((api.OSRIsGeographic)(source.handle) == 0 && (api.OSRIsProjected)(source.handle) == 0)
        {
            return Err("CRS_UNSUPPORTED: source CRS must be geographic or projected horizontal CRS".into());
        }
        if (api.OSRIsCompound)(target.handle) != 0
            || ((api.OSRIsGeographic)(target.handle) == 0 && (api.OSRIsProjected)(target.handle) == 0)
        {
            return Err("CRS_UNSUPPORTED: target CRS must be geographic or projected horizontal CRS".into());
        }
        (api.OSRIsGeographic)(target.handle) != 0
    };

    // Build one or two exact (BallparkAllowed=0, OnlyBest=true) transformation stages.
    // For CGCS2000 (EPSG:4490) <-> WGS84 (EPSG:4326), PROJ's EPSG database has no public grid/Helmert shift;
    // bridge through exact projection to/from their respective geographic CRS using the documented
    // geocentric CGCS2000 ≈ WGS84 equivalence (all projection math remains strictly non-ballpark).
    let mut stages: Vec<CoordTransform<'a>> = Vec::with_capacity(2);
    let mut approximate_datum = false;
    if let Some(direct) = new_exact_transform(api, source.handle, target.handle)? {
        stages.push(direct);
    } else {
        let src_geog = srs_geog_authority(api, source.handle);
        let dst_geog = srs_geog_authority(api, target.handle);
        let bridge = match (src_geog.as_deref(), dst_geog.as_deref()) {
            (Some("EPSG:4490"), Some("EPSG:4326")) => Some((4490, 4326)),
            (Some("EPSG:4326"), Some("EPSG:4490")) => Some((4326, 4490)),
            _ => None,
        };
        let Some((src_bridge_epsg, dst_bridge_epsg)) = bridge else {
            return Err("CRS_TRANSFORM_UNAVAILABLE: best non-ballpark coordinate transformation is unavailable between the specified CRS pair".into());
        };
        let src_mid = epsg_srs(api, src_bridge_epsg)?;
        let dst_mid = epsg_srs(api, dst_bridge_epsg)?;
        let stage1 = new_exact_transform(api, source.handle, src_mid.handle)?.ok_or(
            "CRS_TRANSFORM_UNAVAILABLE: best non-ballpark coordinate transformation is unavailable for source CRS",
        )?;
        let stage2 = new_exact_transform(api, dst_mid.handle, target.handle)?.ok_or(
            "CRS_TRANSFORM_UNAVAILABLE: best non-ballpark coordinate transformation is unavailable for target CRS",
        )?;
        stages.push(stage1);
        stages.push(stage2);
        approximate_datum = true;
    }
    Ok((stages, target_is_geog, approximate_datum))
}

pub(crate) struct ExtractedFeaturesXy {
    pub(crate) features: Vec<Value>,
    pub(crate) xs: Vec<f64>,
    pub(crate) ys: Vec<f64>,
}

pub(crate) fn extract_features_xy(features: &[Value]) -> Result<ExtractedFeaturesXy, String> {
    if features.len() > 100_000 {
        return Err("CRS_LIMIT_EXCEEDED: at most 100000 features per transform request".into());
    }
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut budget = Budget { coordinates: 0, feature_coordinates: 0 };
    let mut output_features = Vec::with_capacity(features.len());
    for feature in features {
        if !feature.is_object() {
            return Err("CRS_REQUEST_INVALID: each feature must be a JSON object".into());
        }
        budget.feature_coordinates = 0;
        if let Some(geom) = feature.get("geometry") {
            collect_geometry_xy(geom, &mut xs, &mut ys, &mut budget)?;
        }
        output_features.push(feature.clone());
    }
    Ok(ExtractedFeaturesXy { features: output_features, xs, ys })
}

pub(crate) fn apply_features_xy(
    output_features: &mut [Value],
    xs: &[f64],
    ys: &[f64],
) -> Result<(), String> {
    if xs.len() != ys.len() {
        return Err("CRS_COORD_INVALID: mismatched X and Y coordinate array lengths".into());
    }
    if xs.is_empty() {
        return Ok(());
    }
    let mut cursor = 0usize;
    for feature in output_features {
        if let Some(geom) = feature.get_mut("geometry") {
            write_back_geometry_xy(geom, xs, ys, &mut cursor)?;
        }
    }
    if cursor != xs.len() {
        return Err("CRS_TRANSFORM_FAILED: coordinate write-back count mismatch".into());
    }
    Ok(())
}

fn validate_xy_slices(xs: &[f64], ys: &[f64]) -> Result<(), String> {
    if xs.len() != ys.len() {
        return Err("CRS_COORD_INVALID: mismatched X and Y coordinate array lengths".into());
    }
    if xs.len() > MAX_COORDS {
        return Err("CRS_COORD_LIMIT: coordinate count exceeds 2000000".into());
    }
    for (&x, &y) in xs.iter().zip(ys.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return Err("CRS_COORD_INVALID: non-finite XY coordinate".into());
        }
    }
    Ok(())
}

fn run_crs_stages(
    api: &Gdal,
    stages: &[Handle],
    target_is_geog: bool,
    xs: &mut [f64],
    ys: &mut [f64],
) -> Result<(), String> {
    if xs.is_empty() {
        return Ok(());
    }
    const CHUNK: usize = 65_536;
    for (xc, yc) in xs.chunks_mut(CHUNK).zip(ys.chunks_mut(CHUNK)) {
        let count = c_int::try_from(xc.len()).map_err(|_| "CRS_COORD_LIMIT: coordinate count overflow")?;
        for &ct_handle in stages {
            let ok = unsafe {
                (api.OCTTransform)(ct_handle, count, xc.as_mut_ptr(), yc.as_mut_ptr(), ptr::null_mut())
            };
            if ok == 0 {
                clear_errors();
                return Err("CRS_TRANSFORM_FAILED: coordinate transformation failed".into());
            }
            for (&x, &y) in xc.iter().zip(yc.iter()) {
                if !x.is_finite() || !y.is_finite() {
                    return Err("CRS_TRANSFORM_FAILED: transformed coordinate is non-finite (NaN/Inf)".into());
                }
            }
        }
        if target_is_geog {
            for (&x, &y) in xc.iter().zip(yc.iter()) {
                if !(-180.0..=180.0).contains(&x) || !(-90.0..=90.0).contains(&y) {
                    return Err("CRS_TRANSFORM_FAILED: transformed geographic coordinate is out of bounds".into());
                }
            }
        }
    }
    Ok(())
}

fn crs_transform_xy_with_api_validated(
    api: &Gdal,
    from_crs: &str,
    to_crs: &str,
    xs: &mut [f64],
    ys: &mut [f64],
) -> Result<bool, String> {
    #[cfg(not(target_os = "emscripten"))]
    let approximate_datum = {
        let mut cache = api.crs_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = cache.iter().position(|e| e.key.0 == from_crs && e.key.1 == to_crs) {
            if pos != 0 {
                if let Some(entry) = cache.remove(pos) {
                    cache.push_front(entry);
                }
            }
        } else {
            let (stages, target_is_geog, approximate_datum) = build_crs_transform_stages(api, from_crs, to_crs)?;
            let raw_stages: Vec<Handle> = stages.into_iter().map(CoordTransform::into_raw).collect();
            cache.push_front(CachedCrsTransform {
                key: (from_crs.to_owned(), to_crs.to_owned()),
                stages: raw_stages,
                target_is_geog,
                approximate_datum,
            });
            while cache.len() > CRS_TRANSFORM_CACHE_CAPACITY {
                if let Some(evicted) = cache.pop_back() {
                    for handle in evicted.stages {
                        if !handle.is_null() {
                            unsafe { (api.OCTDestroyCoordinateTransformation)(handle); }
                        }
                    }
                }
            }
        }
        let entry = cache.front().expect("cached CRS transform present");
        run_crs_stages(api, &entry.stages, entry.target_is_geog, xs, ys)?;
        entry.approximate_datum
    };

    #[cfg(target_os = "emscripten")]
    let approximate_datum = {
        let (stages, target_is_geog, approximate_datum) = build_crs_transform_stages(api, from_crs, to_crs)?;
        let stage_handles: Vec<Handle> = stages.iter().map(|s| s.handle).collect();
        run_crs_stages(api, &stage_handles, target_is_geog, xs, ys)?;
        approximate_datum
    };

    check_errors()?;
    Ok(approximate_datum)
}

#[cfg(not(target_os = "emscripten"))]
#[allow(dead_code)]
pub(crate) fn crs_transform_xy_slice(
    runtime_root: &Path,
    from_crs: &str,
    to_crs: &str,
    xs: &mut [f64],
    ys: &mut [f64],
) -> Result<(), String> {
    validate_xy_slices(xs, ys)?;
    with_gdal(runtime_root, |api| {
        let _ = crs_transform_xy_with_api_validated(api, from_crs, to_crs, xs, ys)?;
        Ok(())
    })
}

fn crs_transform(api: &Gdal, request: &Value) -> Result<Value, String> {
    let from_crs = request
        .get("fromCrs")
        .and_then(Value::as_str)
        .ok_or("CRS_REQUEST_INVALID: missing 'fromCrs'")?;
    let to_crs = request
        .get("toCrs")
        .and_then(Value::as_str)
        .ok_or("CRS_REQUEST_INVALID: missing 'toCrs'")?;
    let features = request
        .get("features")
        .and_then(Value::as_array)
        .ok_or("CRS_REQUEST_INVALID: missing 'features' array")?;

    let mut extracted = extract_features_xy(features)?;
    validate_xy_slices(&extracted.xs, &extracted.ys)?;
    let approximate_datum =
        crs_transform_xy_with_api_validated(api, from_crs, to_crs, &mut extracted.xs, &mut extracted.ys)?;
    apply_features_xy(&mut extracted.features, &extracted.xs, &extracted.ys)?;
    let result = json!({
        "fromCrs": from_crs,
        "toCrs": to_crs,
        "approximateDatum": approximate_datum,
        "features": extracted.features,
    });
    json_size(&result, MAX_RESULT - 1024)?;
    Ok(result)
}

#[cfg(not(target_os = "emscripten"))]
fn gpkg_source_path(path: &Path) -> Result<String, String> {
    let canonical = fs::canonicalize(path).map_err(|_| "GPKG_SOURCE_MISSING: cannot access GeoPackage file")?;
    let info = fs::symlink_metadata(path).map_err(|_| "GPKG_SOURCE_MISSING: cannot access GeoPackage file")?;
    if info.file_type().is_symlink() {
        return Err("GPKG_SOURCE_INVALID: symbolic links are not accepted".into());
    }
    let name = canonical.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    if !(canonical.is_file() && name.ends_with(".gpkg")) {
        return Err("GPKG_SOURCE_INVALID: select a .gpkg file".into());
    }
    let normalized = canonical.to_string_lossy().replace('\\', "/");
    Ok(normalized.strip_prefix("//?/").unwrap_or(&normalized).to_owned())
}

#[cfg(not(target_os = "emscripten"))]
fn is_gpkg_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().ends_with(".gpkg"))
}

#[cfg(not(target_os = "emscripten"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum InferredFieldType {
    Unknown,
    Bool,
    Int64,
    Float64,
    Text,
}

#[cfg(not(target_os = "emscripten"))]
impl InferredFieldType {
    fn merge(self, value: &Value) -> Self {
        match value {
            Value::Null => self,
            Value::Bool(_) => match self {
                Self::Unknown | Self::Bool => Self::Bool,
                _ => Self::Text,
            },
            Value::Number(n) => {
                if n.is_i64() {
                    match self {
                        Self::Unknown | Self::Int64 => Self::Int64,
                        Self::Float64 => Self::Float64,
                        _ => Self::Text,
                    }
                } else if n.as_f64().is_some_and(f64::is_finite) {
                    match self {
                        Self::Unknown | Self::Int64 | Self::Float64 => Self::Float64,
                        _ => Self::Text,
                    }
                } else {
                    Self::Text
                }
            }
            _ => Self::Text,
        }
    }
}

#[cfg(not(target_os = "emscripten"))]
fn detect_geometry_has_z(coords: &Value) -> Result<bool, String> {
    let Some(items) = coords.as_array() else {
        return Err("GPKG_GEOMETRY_INVALID: coordinates must be an array".into());
    };
    if items.is_empty() {
        return Ok(false);
    }
    if items[0].is_number() {
        if items.len() > 3 {
            return Err("GPKG_GEOMETRY_UNSUPPORTED: M/ZM 4D coordinates are not supported".into());
        }
        return Ok(items.len() == 3);
    }
    for child in items {
        if detect_geometry_has_z(child)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(not(target_os = "emscripten"))]
fn write_wkb_header(out: &mut Vec<u8>, wkb_type: u32) {
    out.push(1u8); // NDR little-endian
    out.extend_from_slice(&wkb_type.to_le_bytes());
}

#[cfg(not(target_os = "emscripten"))]
fn write_wkb_u32(out: &mut Vec<u8>, count: usize) -> Result<(), String> {
    let n = u32::try_from(count).map_err(|_| "GPKG_GEOMETRY_INVALID: coordinate count overflow")?;
    out.extend_from_slice(&n.to_le_bytes());
    Ok(())
}

#[cfg(not(target_os = "emscripten"))]
fn write_wkb_pos(pos: &Value, expect_z: bool, budget: &mut Budget, out: &mut Vec<u8>) -> Result<(), String> {
    let items = pos.as_array().ok_or("GPKG_GEOMETRY_INVALID: position must be an array")?;
    if items.len() < 2 {
        return Err("GPKG_COORDINATE_INVALID: position requires at least [x, y]".into());
    }
    if items.len() > 3 {
        return Err("GPKG_GEOMETRY_UNSUPPORTED: M/ZM 4D coordinates are not supported".into());
    }
    let x = items[0].as_f64().ok_or("GPKG_COORDINATE_INVALID: invalid x coordinate")?;
    let y = items[1].as_f64().ok_or("GPKG_COORDINATE_INVALID: invalid y coordinate")?;
    if !x.is_finite() || !y.is_finite() {
        return Err("GPKG_COORDINATE_INVALID: non-finite XY coordinate".into());
    }
    budget.add(1)?;
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    if expect_z {
        let z = items.get(2).and_then(Value::as_f64).unwrap_or(0.0);
        if !z.is_finite() {
            return Err("GPKG_COORDINATE_INVALID: non-finite Z elevation".into());
        }
        out.extend_from_slice(&z.to_le_bytes());
    }
    Ok(())
}

#[cfg(not(target_os = "emscripten"))]
fn write_wkb_seq(seq: &Value, has_z: bool, budget: &mut Budget, out: &mut Vec<u8>) -> Result<(), String> {
    let items = seq.as_array().ok_or("GPKG_GEOMETRY_INVALID: expected coordinate sequence")?;
    if items.is_empty() {
        return Err("GPKG_GEOMETRY_UNSUPPORTED: empty geometry coordinates".into());
    }
    write_wkb_u32(out, items.len())?;
    for p in items {
        write_wkb_pos(p, has_z, budget, out)?;
    }
    Ok(())
}

#[cfg(not(target_os = "emscripten"))]
fn write_wkb_rings(rings: &Value, has_z: bool, budget: &mut Budget, out: &mut Vec<u8>) -> Result<(), String> {
    let items = rings.as_array().ok_or("GPKG_GEOMETRY_INVALID: expected polygon rings")?;
    if items.is_empty() {
        return Err("GPKG_GEOMETRY_UNSUPPORTED: empty polygon".into());
    }
    write_wkb_u32(out, items.len())?;
    for ring in items {
        let pts = ring.as_array().ok_or("GPKG_GEOMETRY_INVALID: ring must be array")?;
        if pts.len() < 4 {
            return Err("GPKG_GEOMETRY_INVALID: polygon ring has fewer than four positions".into());
        }
        write_wkb_seq(ring, has_z, budget, out)?;
    }
    Ok(())
}

#[cfg(not(target_os = "emscripten"))]
fn geojson_to_wkb(geom: &Value, budget: &mut Budget) -> Result<(Vec<u8>, c_int), String> {
    let gtype = geom.get("type").and_then(Value::as_str).ok_or("GPKG_GEOMETRY_INVALID: missing geometry type")?;
    let coords = geom.get("coordinates").ok_or("GPKG_GEOMETRY_INVALID: missing coordinates")?;
    let has_z = detect_geometry_has_z(coords)?;
    let z_off: u32 = if has_z { 1000 } else { 0 };
    let mut out = Vec::with_capacity(64);
    let base_code: u32 = match gtype {
        "Point" => {
            write_wkb_header(&mut out, 1 + z_off);
            write_wkb_pos(coords, has_z, budget, &mut out)?;
            1
        }
        "LineString" => {
            write_wkb_header(&mut out, 2 + z_off);
            write_wkb_seq(coords, has_z, budget, &mut out)?;
            2
        }
        "Polygon" => {
            write_wkb_header(&mut out, 3 + z_off);
            write_wkb_rings(coords, has_z, budget, &mut out)?;
            3
        }
        "MultiPoint" => {
            let items = coords.as_array().ok_or("GPKG_GEOMETRY_INVALID: MultiPoint coordinates must be array")?;
            if items.is_empty() {
                return Err("GPKG_GEOMETRY_UNSUPPORTED: empty MultiPoint".into());
            }
            write_wkb_header(&mut out, 4 + z_off);
            write_wkb_u32(&mut out, items.len())?;
            for p in items {
                write_wkb_header(&mut out, 1 + z_off);
                write_wkb_pos(p, has_z, budget, &mut out)?;
            }
            4
        }
        "MultiLineString" => {
            let items = coords.as_array().ok_or("GPKG_GEOMETRY_INVALID: MultiLineString coordinates must be array")?;
            if items.is_empty() {
                return Err("GPKG_GEOMETRY_UNSUPPORTED: empty MultiLineString".into());
            }
            write_wkb_header(&mut out, 5 + z_off);
            write_wkb_u32(&mut out, items.len())?;
            for line in items {
                write_wkb_header(&mut out, 2 + z_off);
                write_wkb_seq(line, has_z, budget, &mut out)?;
            }
            5
        }
        "MultiPolygon" => {
            let items = coords.as_array().ok_or("GPKG_GEOMETRY_INVALID: MultiPolygon coordinates must be array")?;
            if items.is_empty() {
                return Err("GPKG_GEOMETRY_UNSUPPORTED: empty MultiPolygon".into());
            }
            write_wkb_header(&mut out, 6 + z_off);
            write_wkb_u32(&mut out, items.len())?;
            for poly in items {
                write_wkb_header(&mut out, 3 + z_off);
                write_wkb_rings(poly, has_z, budget, &mut out)?;
            }
            6
        }
        _ => return Err(format!("GPKG_GEOMETRY_UNSUPPORTED: unsupported geometry type '{gtype}'")),
    };
    Ok((out, (base_code + z_off) as c_int))
}

#[cfg(not(target_os = "emscripten"))]
struct TempGpkgGuard {
    path: PathBuf,
    active: bool,
}

#[cfg(not(target_os = "emscripten"))]
impl Drop for TempGpkgGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
            let base = self.path.as_os_str().to_string_lossy();
            let _ = fs::remove_file(format!("{base}-wal"));
            let _ = fs::remove_file(format!("{base}-shm"));
            let _ = fs::remove_file(format!("{base}-journal"));
        }
    }
}

#[cfg(not(target_os = "emscripten"))]
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(not(target_os = "emscripten"))]
fn make_temp_gpkg_path(parent: &Path) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for _ in 0..32 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        // Must end with `.gpkg` so GDAL's GeoPackage driver does not emit an extension warning.
        let candidate = parent.join(format!(".zgis-{pid:08x}-{nanos:016x}-{seq:04x}.tmp.gpkg"));
        if fs::symlink_metadata(&candidate).is_err() {
            return Ok(candidate);
        }
    }
    Err("GPKG_TEMP_FAILED: cannot allocate unique temporary GeoPackage filename".into())
}

#[cfg(not(target_os = "emscripten"))]
fn publish_temp_without_overwrite(temp: &Path, target: &Path) -> Result<(), String> {
    if fs::symlink_metadata(target).is_ok() {
        return Err("GPKG_TARGET_EXISTS: target GeoPackage already exists; refusing to overwrite".into());
    }
    match fs::hard_link(temp, target) {
        Ok(()) => {
            let _ = fs::remove_file(temp);
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            Err("GPKG_TARGET_EXISTS: target GeoPackage already exists; refusing to overwrite".into())
        }
        Err(err) if err.kind() == io::ErrorKind::Unsupported => {
            if fs::symlink_metadata(target).is_ok() {
                return Err("GPKG_TARGET_EXISTS: target GeoPackage already exists; refusing to overwrite".into());
            }
            fs::rename(temp, target).map_err(|e| format!("GPKG_PUBLISH_FAILED: cannot move temporary GeoPackage into place ({e})"))
        }
        Err(err) => Err(format!("GPKG_PUBLISH_FAILED: cannot publish GeoPackage ({err})")),
    }
}

#[cfg(not(target_os = "emscripten"))]
fn gpkg_write(api: &Gdal, request: &Value) -> Result<Value, String> {
    let gpkg = api
        .gpkg
        .as_ref()
        .ok_or("GPKG_RUNTIME_UNSUPPORTED: bundled GDAL does not include the GPKG driver")?;
    let target_str = request
        .get("path")
        .and_then(Value::as_str)
        .ok_or("GPKG_REQUEST_INVALID: missing 'path'")?;
    let layer_name = request
        .get("layerName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("GPKG_REQUEST_INVALID: missing or empty 'layerName'")?;
    if layer_name.len() > 128
        || layer_name.contains('\0')
        || layer_name.contains('/')
        || layer_name.contains('\\')
        || layer_name.contains("..")
        || layer_name.chars().any(char::is_control)
    {
        return Err("GPKG_REQUEST_INVALID: invalid layerName".into());
    }
    let crs_str = request
        .get("crs")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("EPSG:4326");
    let features = request
        .get("features")
        .and_then(Value::as_array)
        .ok_or("GPKG_REQUEST_INVALID: missing 'features' array")?;
    if features.len() > 100_000 {
        return Err("GPKG_LIMIT_EXCEEDED: at most 100000 features per GeoPackage write".into());
    }

    let target = Path::new(target_str);
    if !is_gpkg_path(target) {
        return Err("GPKG_PATH_INVALID: target path must end with .gpkg".into());
    }
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err("GPKG_PATH_INVALID: parent directory does not exist".into());
    }
    if fs::symlink_metadata(target).is_ok() {
        return Err("GPKG_TARGET_EXISTS: target GeoPackage already exists; refusing to overwrite".into());
    }

    let srs = parse_srs(api, crs_str)?;
    unsafe {
        if (api.OSRIsCompound)(srs.handle) != 0
            || ((api.OSRIsGeographic)(srs.handle) == 0 && (api.OSRIsProjected)(srs.handle) == 0)
        {
            return Err("GPKG_CRS_UNSUPPORTED: only geographic or projected horizontal CRS is supported".into());
        }
    }

    // Pre-validate geometries (encoding to ISO WKB & checking coordinate budgets) and infer layer schema
    let mut prepared_geoms: Vec<Option<Vec<u8>>> = Vec::with_capacity(features.len());
    let mut declared_geom_type: Option<c_int> = None;
    let mut mixed_geom = false;
    let mut field_order: Vec<String> = Vec::new();
    let mut field_types: HashMap<String, InferredFieldType> = HashMap::new();
    let mut budget = Budget { coordinates: 0, feature_coordinates: 0 };

    for feature in features {
        if !feature.is_object() {
            return Err("GPKG_REQUEST_INVALID: each feature must be a JSON object".into());
        }
        budget.feature_coordinates = 0;
        let geom = feature.get("geometry").unwrap_or(&Value::Null);
        if geom.is_null() {
            prepared_geoms.push(None);
        } else {
            let (wkb, wkb_code) = geojson_to_wkb(geom, &mut budget)?;
            match declared_geom_type {
                None => declared_geom_type = Some(wkb_code),
                Some(prev) if prev != wkb_code => mixed_geom = true,
                _ => {}
            }
            prepared_geoms.push(Some(wkb));
        }
        if let Some(props) = feature.get("properties").and_then(Value::as_object) {
            for (k, v) in props {
                if k.is_empty() || k.len() > 4096 || k.contains('\0') {
                    return Err("GPKG_FIELD_INVALID: invalid property field name".into());
                }
                if !field_types.contains_key(k) {
                    if field_order.len() >= 1023 {
                        return Err("GPKG_FIELD_LIMIT: layer exceeds 1023 attribute fields".into());
                    }
                    field_order.push(k.clone());
                    field_types.insert(k.clone(), InferredFieldType::Unknown);
                }
                if let Some(entry) = field_types.get_mut(k) {
                    *entry = entry.merge(v);
                }
            }
        }
    }

    let layer_wkb_type = if mixed_geom { 0 } else { declared_geom_type.unwrap_or(0) };
    let temp_path = make_temp_gpkg_path(parent)?;
    // Declared BEFORE `dataset` so `dataset` drops (GDALClose) BEFORE temp cleanup on error.
    let mut temp_guard = TempGpkgGuard { path: temp_path.clone(), active: true };
    let temp_path_str = temp_path.to_string_lossy().replace('\\', "/");
    let temp_c = cstring(&temp_path_str)?;
    let driver_c = cstring("GPKG")?;
    let layer_c = cstring(layer_name)?;

    {
        let driver = unsafe { (gpkg.GDALGetDriverByName)(driver_c.as_ptr()) };
        if driver.is_null() {
            return Err("GPKG_DRIVER_MISSING: GPKG driver is not registered".into());
        }
        let ds_handle = unsafe { (gpkg.GDALCreate)(driver, temp_c.as_ptr(), 0, 0, 0, 0, ptr::null()) };
        if ds_handle.is_null() {
            return check_errors().and(Err("GPKG_CREATE_FAILED: cannot create temporary GeoPackage".into()));
        }
        let dataset = Dataset { api, handle: ds_handle };

        let has_fid_collision = field_order.iter().any(|k| k.eq_ignore_ascii_case("fid"));
        let fid_opt = if has_fid_collision { Some(cstring("FID=_zgis_fid")?) } else { None };
        let lco_ptrs: Vec<*const c_char> = fid_opt.iter().map(|s| s.as_ptr()).chain(Some(ptr::null())).collect();
        let lco = if has_fid_collision { lco_ptrs.as_ptr() } else { ptr::null() };

        let layer = unsafe { (gpkg.GDALDatasetCreateLayer)(dataset.handle, layer_c.as_ptr(), srs.handle, layer_wkb_type, lco) };
        if layer.is_null() {
            return check_errors().and(Err("GPKG_LAYER_CREATE_FAILED: cannot create GeoPackage layer".into()));
        }

        // Create attribute fields
        let mut field_specs: Vec<(String, InferredFieldType)> = Vec::with_capacity(field_order.len());
        for name in &field_order {
            let kind = field_types[name];
            let (ogr_type, subtype) = match kind {
                InferredFieldType::Bool => (0, 1),
                InferredFieldType::Int64 => (12, 0),
                InferredFieldType::Float64 => (2, 0),
                InferredFieldType::Text | InferredFieldType::Unknown => (4, 0),
            };
            let name_c = cstring(name)?;
            let fld = unsafe { (gpkg.OGR_Fld_Create)(name_c.as_ptr(), ogr_type) };
            if fld.is_null() {
                return Err("GPKG_FIELD_CREATE_FAILED: cannot allocate field definition".into());
            }
            if subtype != 0 {
                unsafe { (gpkg.OGR_Fld_SetSubType)(fld, subtype); }
            }
            let err = unsafe { (gpkg.OGR_L_CreateField)(layer, fld, 1) };
            unsafe { (gpkg.OGR_Fld_Destroy)(fld); }
            if err != 0 {
                return check_errors().and(Err(format!("GPKG_FIELD_CREATE_FAILED: cannot create field '{name}'")));
            }
            field_specs.push((name.clone(), kind));
        }

        let defn = unsafe { (api.OGR_L_GetLayerDefn)(layer) };
        if defn.is_null() {
            return Err("GPKG_LAYER_INVALID: missing layer definition".into());
        }

        let tx_started = unsafe { (gpkg.GDALDatasetStartTransaction)(dataset.handle, 0) } == 0;
        for (idx, feature) in features.iter().enumerate() {
            let feat_handle = unsafe { (gpkg.OGR_F_Create)(defn) };
            if feat_handle.is_null() {
                return Err("GPKG_FEATURE_CREATE_FAILED: cannot allocate OGR feature".into());
            }
            let feat = Feature { api, handle: feat_handle };
            if let Some(ref wkb) = prepared_geoms[idx] {
                let len = c_int::try_from(wkb.len())
                    .map_err(|_| "GPKG_GEOMETRY_INVALID: WKB buffer exceeds size limit")?;
                let mut geom_handle: Handle = ptr::null_mut();
                let err = unsafe {
                    (gpkg.OGR_G_CreateFromWkb)(
                        wkb.as_ptr().cast(),
                        ptr::null_mut(),
                        &mut geom_handle,
                        len,
                    )
                };
                if err != 0 || geom_handle.is_null() {
                    if !geom_handle.is_null() {
                        unsafe { (gpkg.OGR_G_DestroyGeometry)(geom_handle); }
                    }
                    return check_errors().and(Err("GPKG_GEOMETRY_INVALID: GDAL could not parse geometry WKB".into()));
                }
                let set_err = unsafe { (gpkg.OGR_F_SetGeometryDirectly)(feat.handle, geom_handle) };
                if set_err != 0 {
                    unsafe { (gpkg.OGR_G_DestroyGeometry)(geom_handle); }
                    return check_errors().and(Err("GPKG_GEOMETRY_INVALID: cannot attach geometry to feature".into()));
                }
            }
            let props = feature.get("properties").and_then(Value::as_object);
            for (field_idx, (field_name, field_type)) in field_specs.iter().enumerate() {
                let fidx = field_idx as c_int;
                let val = props.and_then(|p| p.get(field_name)).unwrap_or(&Value::Null);
                if val.is_null() {
                    unsafe { (gpkg.OGR_F_SetFieldNull)(feat.handle, fidx); }
                    continue;
                }
                match field_type {
                    InferredFieldType::Bool => {
                        let b = val.as_bool().unwrap_or(false);
                        unsafe { (gpkg.OGR_F_SetFieldInteger64)(feat.handle, fidx, if b { 1 } else { 0 }); }
                    }
                    InferredFieldType::Int64 => {
                        let n = val.as_i64().ok_or("GPKG_FIELD_INVALID: expected 64-bit integer attribute")?;
                        unsafe { (gpkg.OGR_F_SetFieldInteger64)(feat.handle, fidx, n); }
                    }
                    InferredFieldType::Float64 => {
                        let n = val.as_f64().ok_or("GPKG_FIELD_INVALID: expected numeric attribute")?;
                        if !n.is_finite() {
                            return Err("GPKG_FIELD_INVALID: non-finite numeric attribute".into());
                        }
                        unsafe { (gpkg.OGR_F_SetFieldDouble)(feat.handle, fidx, n); }
                    }
                    InferredFieldType::Text | InferredFieldType::Unknown => {
                        let owned;
                        let s = match val {
                            Value::String(s) => s.as_str(),
                            other => {
                                owned = other.to_string();
                                owned.as_str()
                            }
                        };
                        if s.len() > MAX_FIELD_BYTES {
                            return Err("GPKG_FIELD_LIMIT: attribute text exceeds 1 MiB".into());
                        }
                        let val_c = cstring(s)?;
                        unsafe { (gpkg.OGR_F_SetFieldString)(feat.handle, fidx, val_c.as_ptr()); }
                    }
                }
            }
            let create_err = unsafe { (gpkg.OGR_L_CreateFeature)(layer, feat.handle) };
            drop(feat);
            if create_err != 0 {
                return check_errors().and(Err("GPKG_WRITE_FAILED: cannot write feature into GeoPackage".into()));
            }
        }
        if tx_started {
            let commit_err = unsafe { (gpkg.GDALDatasetCommitTransaction)(dataset.handle) };
            if commit_err != 0 {
                return check_errors().and(Err("GPKG_COMMIT_FAILED: cannot commit GeoPackage transaction".into()));
            }
        }
        // Explicitly close GDALDataset before renaming to guarantee SQLite releases Windows file locks!
        dataset.close()?;
    }

    publish_temp_without_overwrite(&temp_path, target)?;
    temp_guard.active = false;
    let bytes = fs::metadata(target).map(|m| m.len()).unwrap_or(0);
    Ok(json!({
        "path": target.to_string_lossy(),
        "layerName": layer_name,
        "crs": crs_str,
        "featureCount": features.len(),
        "bytes": bytes,
    }))
}

fn open_and_handle_dataset(api: &Gdal, request: &Value, operation: &str, force_gpkg: bool) -> Result<Value, String> {
    let raw_path = request["path"].as_str().ok_or("GDB_REQUEST_INVALID: missing source path")?;
    let source = Path::new(raw_path);
    #[cfg(not(target_os = "emscripten"))]
    let (driver_name, opened_path, is_gpkg) = if force_gpkg || is_gpkg_path(source) {
        if api.gpkg.is_none() {
            return Err("GPKG_RUNTIME_UNSUPPORTED: bundled GDAL does not include the GPKG driver".into());
        }
        ("GPKG", gpkg_source_path(source)?, true)
    } else {
        let canonical = crate::gdb_contract::source_path(source)?;
        ("OpenFileGDB", dataset_path(&canonical)?, false)
    };
    #[cfg(target_os = "emscripten")]
    let (driver_name, opened_path, is_gpkg) = {
        if force_gpkg {
            return Err("GPKG_RUNTIME_UNSUPPORTED: GeoPackage is only available on desktop".into());
        }
        let canonical = crate::gdb_contract::source_path(source)?;
        ("OpenFileGDB", dataset_path(&canonical)?, false)
    };

    let path_c = cstring(&opened_path)?;
    let driver_c = cstring(driver_name)?;
    let drivers = [driver_c.as_ptr(), ptr::null()];
    // GDAL_OF_VECTOR (4) | GDAL_OF_VERBOSE_ERROR (64) | GDAL_OF_READONLY (0)
    let handle = unsafe { (api.GDALOpenEx)(path_c.as_ptr(), 4 | 64, drivers.as_ptr(), ptr::null(), ptr::null()) };
    if handle.is_null() {
        return check_errors().and(Err(if is_gpkg {
            "GPKG_OPEN_FAILED: source is not a supported GeoPackage".into()
        } else {
            "GDB_OPEN_FAILED: source is not a supported File Geodatabase".into()
        }));
    }
    let dataset = Dataset { api, handle };
    check_errors()?;
    let count = unsafe { (api.GDALDatasetGetLayerCount)(handle) };
    if !(0..=2048).contains(&count) {
        return Err("GDB_CATALOG_LIMIT: dataset exceeds 2048 layers".into());
    }
    if operation == "read" || operation == "gpkg_read" {
        let name = request["layerName"].as_str().ok_or("GDB_REQUEST_INVALID: missing layer name")?;
        for index in 0..count {
            let layer = unsafe { (api.GDALDatasetGetLayer)(handle, index) };
            if !layer.is_null() && unsafe { text((api.OGR_L_GetName)(layer)) } == name {
                return read_layer(api, handle, layer, request, is_gpkg);
            }
        }
        return Err("GDB_LAYER_MISSING: selected layer does not exist".into());
    }
    let groups = api.groups(dataset.handle)?;
    let mut layers = Vec::new();
    let mut seen = HashSet::new();
    for index in 0..count {
        let layer = unsafe { (api.GDALDatasetGetLayer)(handle, index) };
        if layer.is_null() {
            return Err("GDB_CATALOG_INVALID: cannot access a layer".into());
        }
        let name = unsafe { text((api.OGR_L_GetName)(layer)) };
        if name.is_empty() || !seen.insert(name.clone()) {
            return Err("GDB_CATALOG_INVALID: empty or duplicate layer name".into());
        }
        let kind = unsafe { (api.OGR_L_GetGeomType)(layer) };
        let (base, measured) = geometry_kind(kind);
        let (source_crs, source_wkt, cgcs) = source_srs(api, layer)?;
        let geom_ok = if is_gpkg {
            !measured && (base == 0 || (1..=6).contains(&base))
        } else {
            !measured && (1..=6).contains(&base)
        };
        let reason = if !geom_ok {
            Some("Only ordinary Point/LineString/Polygon and Multi XY/XYZ vector layers can be loaded; non-spatial tables, M/ZM, curves and collections are unsupported")
        } else if source_wkt.is_empty() {
            Some("Source CRS is missing; pre-convert using a verified CRS")
        } else {
            None
        };
        let schema = fields(api, handle, layer)?;
        let mut warnings = Vec::new();
        if schema.iter().any(|f| !supported_field(f.kind)) {
            warnings.push("Unsupported binary/list fields must be deselected before reading");
        }
        if cgcs {
            warnings.push("CGCS2000: explicitly enable approximate datum conversion for non-survey use if an exact WGS84 operation is unavailable");
        }
        let feature_count = unsafe { (api.OGR_L_GetFeatureCount)(layer, 0) };
        let mut value = json!({
            "name": name,
            "geometryType": geometry_name(kind),
            "featureCount": if (0..=9_007_199_254_740_991).contains(&feature_count) { Some(feature_count) } else { None },
            "sourceCrs": source_crs,
            "sourceCrsWkt": source_wkt,
            "fields": schema.iter().map(|f| &f.metadata).collect::<Vec<_>>(),
            "supported": reason.is_none(),
            "warnings": warnings,
        });
        if let Some(reason) = reason {
            value["reason"] = json!(reason);
        }
        if let Some(group) = groups.get(&name) {
            value["group"] = json!(group);
        }
        let alias = unsafe { text((api.GDALGetMetadataItem)(layer, cstring("ALIAS_NAME")?.as_ptr(), ptr::null())) };
        if !alias.is_empty() {
            value["alias"] = json!(alias);
        }
        layers.push(value);
    }
    check_errors()?;
    let warning = if is_gpkg {
        "GeoPackage is opened read-only."
    } else {
        "GDB is opened read-only. Relationships, topology, attachments and rasters are not imported."
    };
    let result = json!({"layers": layers, "warnings": [warning]});
    json_size(&result, 8 * 1024 * 1024)?;
    Ok(result)
}

pub(crate) fn handle_request(root: &Path, request: &Value) -> Result<Value, String> {
    let operation = request
        .get("operation")
        .or_else(|| request.get("op"))
        .and_then(Value::as_str)
        .ok_or("GDB_REQUEST_INVALID: missing operation")?;
    with_gdal(root, |api| match operation {
        "catalog" | "open" => open_and_handle_dataset(api, request, "catalog", false),
        "read" => open_and_handle_dataset(api, request, "read", false),
        "gpkg_open" => open_and_handle_dataset(api, request, "gpkg_open", true),
        "gpkg_read" => open_and_handle_dataset(api, request, "gpkg_read", true),
        "crs_identify" => crs_identify(api, request),
        "crs_transform" => crs_transform(api, request),
        "gpkg_write" => {
            #[cfg(not(target_os = "emscripten"))]
            {
                gpkg_write(api, request)
            }
            #[cfg(target_os = "emscripten")]
            {
                Err("GPKG_RUNTIME_UNSUPPORTED: gpkg_write is not available on emscripten".into())
            }
        }
        _ => Err("GDB_REQUEST_INVALID: unsupported operation".into()),
    })
}

pub(crate) fn execute(runtime_root: &Path, request: &Value) -> Result<Value, String> {
    handle_request(runtime_root, request)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn geometry_flags_reject_measured_without_confusing_z() {
        assert_eq!(geometry_kind(1), (1, false));
        assert_eq!(geometry_kind(0x8000_0001u32 as i32), (1, false));
        assert_eq!(geometry_kind(1003), (3, false));
        assert_eq!(geometry_kind(2001), (1, true));
        assert_eq!(geometry_kind(3006), (6, true));
    }
    #[test]
    fn unsafe_integers_remain_exact_text_and_null_is_not_empty() {
        assert_eq!(integer_value(42), json!(42));
        assert_eq!(integer_value(9_007_199_254_740_992), json!("9007199254740992"));
        assert_eq!(integer_value(i64::MIN), json!(i64::MIN.to_string()));
        assert_ne!(Value::Null, json!(""));
    }
    #[test]
    fn coordinate_budget_counts_xyz_as_one_position() {
        let mut budget = Budget { coordinates: MAX_COORDS - 1, feature_coordinates: 0 };
        assert!(budget.add(1).is_ok());
        assert!(budget.add(1).is_err());
        let mut budget = Budget { coordinates: 0, feature_coordinates: MAX_FEATURE_COORDS };
        assert!(budget.add(1).is_err());
    }
    #[test]
    fn candidate_and_truncation_probe_cannot_exhaust_the_output_budget() {
        let mut output = Budget { coordinates: MAX_COORDS - 1, feature_coordinates: 0 };
        let mut rejected = Budget { coordinates: 0, feature_coordinates: 0 };
        rejected.add(MAX_FEATURE_COORDS).unwrap();
        // A rejected range candidate/probe remains isolated from accepted data.
        assert_eq!(output.coordinates, MAX_COORDS - 1);
        let mut accepted = Budget { coordinates: 0, feature_coordinates: 0 };
        accepted.add(1).unwrap();
        output.add(accepted.feature_coordinates).unwrap();
        assert_eq!(output.coordinates, MAX_COORDS);
        assert!(output.add(1).is_err());
    }
    #[test]
    fn output_budget_counts_utf8_and_json_escaping() {
        let value = json!({"name":"中文\n\""});
        let bytes = serde_json::to_vec(&value).unwrap().len();
        assert_eq!(json_size(&value, bytes).unwrap(), bytes);
        assert!(json_size(&value, bytes - 1).is_err());
    }
    #[test]
    fn bounds_recheck_excludes_null_and_outside_geometries() {
        let bounds = [110.0, 20.0, 120.0, 30.0];
        assert!(geometry_intersects_bounds(&json!({"type":"Point","coordinates":[115.0,25.0,9.0]}), bounds));
        assert!(!geometry_intersects_bounds(&json!({"type":"Point","coordinates":[0.0,0.0]}), bounds));
        assert!(!geometry_intersects_bounds(&Value::Null, bounds));
    }
    #[test]
    fn zip_source_requires_one_safe_top_level_gdb() {
        use std::io::Write;
        fn archive(path: &Path, names: &[&str]) {
            let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
            for name in names {
                zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(b"fixture").unwrap();
            }
            zip.finish().unwrap();
        }
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("source.gdb.zip");
        archive(&path, &["source.gdb/a00000001.gdbtable"]);
        assert!(dataset_path(&path).unwrap().ends_with("}/source.gdb"));
        archive(&path, &["first.gdb/a.gdbtable", "second.gdb/a.gdbtable"]);
        assert!(dataset_path(&path).is_err());
        archive(&path, &["../source.gdb/a.gdbtable"]);
        assert!(dataset_path(&path).is_err());
        archive(&path, &["README.txt", "source.gdb/a.gdbtable"]);
        assert!(dataset_path(&path).is_err());
    }
    #[cfg(not(target_os = "emscripten"))]
    #[test]
    fn geojson_to_wkb_encodes_2d_and_3d_iso_wkb_headers_and_coords() {
        let mut budget = Budget { coordinates: 0, feature_coordinates: 0 };
        let (pt, code) = geojson_to_wkb(&json!({"type":"Point","coordinates":[114.5, 30.25]}), &mut budget).unwrap();
        assert_eq!(code, 1);
        assert_eq!(pt.len(), 1 + 4 + 16);
        assert_eq!(pt[0], 1);
        assert_eq!(u32::from_le_bytes(pt[1..5].try_into().unwrap()), 1);
        assert_eq!(f64::from_le_bytes(pt[5..13].try_into().unwrap()), 114.5);
        assert_eq!(f64::from_le_bytes(pt[13..21].try_into().unwrap()), 30.25);

        let (pt3, code3) = geojson_to_wkb(&json!({"type":"Point","coordinates":[114.5, 30.25, 12.0]}), &mut budget).unwrap();
        assert_eq!(code3, 1001);
        assert_eq!(pt3.len(), 1 + 4 + 24);
        assert_eq!(u32::from_le_bytes(pt3[1..5].try_into().unwrap()), 1001);
        assert_eq!(f64::from_le_bytes(pt3[21..29].try_into().unwrap()), 12.0);

        let (poly, pcode) = geojson_to_wkb(&json!({"type":"Polygon","coordinates":[[[0.0,0.0],[1.0,0.0],[1.0,1.0],[0.0,0.0]]]}), &mut budget).unwrap();
        assert_eq!(pcode, 3);
        assert_eq!(poly.len(), 1 + 4 + 4 + 4 + 4 * 16);

        let (mp, mpcode) = geojson_to_wkb(&json!({"type":"MultiPoint","coordinates":[[1.0,2.0,3.0],[4.0,5.0,6.0]]}), &mut budget).unwrap();
        assert_eq!(mpcode, 1004);
        assert_eq!(mp.len(), 1 + 4 + 4 + 2 * (1 + 4 + 24));
    }
}
