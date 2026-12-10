//! Read-only MCP bearer token retrieval from environment override or OS credential store.
//! Matches `src-tauri/src/mcp_credentials.rs` (Windows Credential Manager `zGIS/MCP`)
//! and `src-tauri/src/macos_security.rs` (macOS Keychain service `zGIS`, account `zGIS/MCP`).

use crate::error::BridgeError;
use std::fmt;

pub const TARGET: &str = "zGIS/MCP";
pub const ENV_TOKEN: &str = "ZGIS_MCP_TOKEN";

#[cfg(target_os = "macos")]
const MACOS_SERVICE: &str = "zGIS";

/// Wrapper around the bearer token that prevents accidental logging and wipes memory on drop.
pub struct SecretToken(String);

impl SecretToken {
    pub fn new(token: String) -> Self {
        Self(token)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for SecretToken {
    fn drop(&mut self) {
        // SAFETY: Replacing UTF-8 bytes with ASCII NUL (0x00) preserves valid UTF-8.
        unsafe {
            self.0.as_bytes_mut().fill(0);
        }
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Load token with priority:
/// 1. Explicit in-process override (for isolated tests)
/// 2. `ZGIS_MCP_TOKEN` environment variable
/// 3. OS credential store (Windows Credential Manager / macOS Keychain)
pub fn load_token(explicit_override: Option<&str>) -> Result<SecretToken, BridgeError> {
    if let Some(val) = explicit_override {
        let trimmed = val.trim();
        if trimmed.is_empty() {
            return Err(BridgeError::AuthFailed {
                detail: "MCP 令牌为空".into(),
            });
        }
        return Ok(SecretToken::new(trimmed.to_owned()));
    }

    if let Ok(env_val) = std::env::var(ENV_TOKEN) {
        let trimmed = env_val.trim();
        if trimmed.is_empty() {
            return Err(BridgeError::AuthFailed {
                detail: format!("环境变量 {ENV_TOKEN} 已设置但为空"),
            });
        }
        return Ok(SecretToken::new(trimmed.to_owned()));
    }

    read_os_token()
}

#[cfg(windows)]
fn read_os_token() -> Result<SecretToken, BridgeError> {
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_NOT_FOUND},
        Security::Credentials::{CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC},
    };

    let target: Vec<u16> = TARGET.encode_utf16().chain(Some(0)).collect();
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();

    // SAFETY: `target` is NUL-terminated UTF-16 and `credential` is a valid out-pointer.
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_NOT_FOUND {
            return Err(BridgeError::AuthFailed {
                detail: "Windows 凭据管理器中缺少 zGIS/MCP 令牌，请先在 zGIS 中启用 MCP 服务"
                    .into(),
            });
        }
        return Err(BridgeError::AuthFailed {
            detail: "无法读取 Windows 凭据管理器中的 zGIS/MCP 固定令牌".into(),
        });
    }

    // SAFETY: `CredReadW` succeeded so `credential` is non-null until `CredFree`.
    let result = unsafe {
        let cred = &*credential;
        if cred.CredentialBlobSize != 72 || cred.CredentialBlob.is_null() {
            Err(BridgeError::AuthFailed {
                detail: "Windows 凭据管理器中的 zGIS/MCP 令牌格式无效（期望 72 字节 UTF-16 UUID）"
                    .into(),
            })
        } else {
            let blob = std::slice::from_raw_parts(cred.CredentialBlob.cast::<u16>(), 36);
            String::from_utf16(blob)
                .ok()
                .filter(|value| uuid::Uuid::parse_str(value).is_ok())
                .map(SecretToken::new)
                .ok_or_else(|| BridgeError::AuthFailed {
                    detail: "Windows 凭据管理器中的 zGIS/MCP 令牌不是有效的 UUID".into(),
                })
        }
    };

    // SAFETY: Freeing the buffer allocated by `CredReadW`.
    unsafe {
        CredFree(credential.cast());
    }

    result
}

#[cfg(target_os = "macos")]
fn read_os_token() -> Result<SecretToken, BridgeError> {
    use security_framework::passwords::get_generic_password;

    match get_generic_password(MACOS_SERVICE, TARGET) {
        Ok(mut bytes) => {
            let parsed = String::from_utf8(bytes.clone())
                .ok()
                .filter(|token| token.len() == 36 && uuid::Uuid::parse_str(token).is_ok())
                .map(SecretToken::new)
                .ok_or_else(|| BridgeError::AuthFailed {
                    detail: "macOS 钥匙串中的 zGIS/MCP 固定令牌格式无效".into(),
                });
            bytes.fill(0);
            parsed
        }
        Err(error) if error.code() == -25300 => Err(BridgeError::AuthFailed {
            detail: "macOS 钥匙串中缺少 zGIS/MCP 令牌，请先在 zGIS 中启用 MCP 服务".into(),
        }),
        Err(_) => Err(BridgeError::AuthFailed {
            detail: "无法读取 macOS 钥匙串中的 zGIS/MCP 令牌，请检查钥匙串访问权限".into(),
        }),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn read_os_token() -> Result<SecretToken, BridgeError> {
    Err(BridgeError::AuthFailed {
        detail: "当前平台不支持系统凭据库直读，请通过环境变量 ZGIS_MCP_TOKEN 提供令牌".into(),
    })
}
