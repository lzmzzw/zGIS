//! Shared native / Emscripten GDB input validation.
use std::{fs, path::{Path, PathBuf}};

fn reject_unsafe_gdb_path(path: &Path) -> Result<(), String> {
    let raw = path.to_string_lossy();
    let is_verbatim_disk = raw.starts_with(r"\\?\")
        && !raw.to_ascii_uppercase().starts_with(r"\\?\UNC\");
    if !is_verbatim_disk && (raw.starts_with(r"\\") || raw.starts_with("//")) {
        return Err("GDB_SOURCE_INVALID: network share or device paths are not accepted".into());
    }
    for comp in path.components() {
        match comp {
            std::path::Component::Prefix(p) => {
                if matches!(
                    p.kind(),
                    std::path::Prefix::UNC(_, _)
                        | std::path::Prefix::VerbatimUNC(_, _)
                        | std::path::Prefix::DeviceNS(_)
                ) {
                    return Err("GDB_SOURCE_INVALID: network share or device paths are not accepted".into());
                }
            }
            std::path::Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.contains(':') {
                    return Err("GDB_SOURCE_INVALID: illegal colon or alternate data stream".into());
                }
                let lower = s.to_ascii_lowercase();
                if lower == "_credentials" || lower.starts_with("_crede~") {
                    return Err("GDB_SOURCE_INVALID: credentials directory is forbidden".into());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn source_path(path: &Path) -> Result<PathBuf, String> {
    reject_unsafe_gdb_path(path)?;
    let info = fs::symlink_metadata(path).map_err(|_| "GDB_SOURCE_MISSING: cannot access source")?;
    if info.file_type().is_symlink() { return Err("GDB_SOURCE_INVALID: symbolic links are not accepted".into()); }
    let canonical = fs::canonicalize(path).map_err(|_| "GDB_SOURCE_MISSING: cannot access source")?;
    reject_unsafe_gdb_path(&canonical)?;
    let name = canonical.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    if !(canonical.is_dir() && name.ends_with(".gdb") || canonical.is_file() && name.ends_with(".gdb.zip")) {
        return Err("GDB_SOURCE_INVALID: select a .gdb directory or .gdb.zip file".into());
    }
    Ok(canonical)
}

pub(crate) fn validate_read(limit: u32, fields: Option<&[String]>, bounds: Option<[f64; 4]>) -> Result<(), String> {
    if !(1..=100_000).contains(&limit) { return Err("GDB_LIMIT_INVALID: read limit must be between 1 and 100000".into()); }
    if let Some(fields) = fields {
        let mut seen = std::collections::HashSet::new();
        if fields.len() > 1024 || fields.iter().any(|f| f.is_empty() || f.len() > 4096 || f.contains('\0') || !seen.insert(f)) {
            return Err("GDB_FIELDS_INVALID: invalid or duplicate field selection".into());
        }
    }
    if let Some([west, south, east, north]) = bounds {
        if ![west, south, east, north].iter().all(|n| n.is_finite()) || west < -180.0 || east > 180.0 || south < -90.0 || north > 90.0 || west >= east || south >= north {
            return Err("GDB_BOUNDS_INVALID: bounds must be west,south,east,north in WGS84 without crossing the date line".into());
        }
    }
    Ok(())
}

