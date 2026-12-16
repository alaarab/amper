//! Synchronous SDK calls report write failures and exact read sizes.
use super::{Steam, sys};
use amper_save::{CloudSave, MAX_BYTES, check_slot};
use std::{
    ffi::CString,
    io::{self, Error, ErrorKind},
};

fn file(slot: &str) -> io::Result<CString> {
    check_slot(slot)?;
    Ok(CString::new(format!("slot-{slot}.sav"))?)
}

#[allow(unsafe_code)]
impl Steam {
    fn storage(&self) -> io::Result<*mut sys::ISteamRemoteStorage> {
        // SAFETY: self owns the initialized SDK client for the duration of each call.
        unsafe {
            let api = sys::SteamAPI_SteamRemoteStorage_v016();
            if api.is_null()
                || !sys::SteamAPI_ISteamRemoteStorage_IsCloudEnabledForAccount(api)
                || !sys::SteamAPI_ISteamRemoteStorage_IsCloudEnabledForApp(api)
            {
                return Err(Error::new(
                    ErrorKind::PermissionDenied,
                    "Steam Cloud disabled",
                ));
            }
            Ok(api)
        }
    }
}
#[allow(unsafe_code)]
impl CloudSave for Steam {
    fn upload(&self, slot: &str, data: &[u8]) -> io::Result<()> {
        let name = file(slot)?;
        let api = self.storage()?;
        if data.is_empty() || data.len() > 100 * 1024 * 1024 {
            return Err(Error::new(ErrorKind::InvalidInput, "bad cloud save size"));
        }
        // SAFETY: name and bytes live through this synchronous call. Length fits i32.
        if unsafe {
            sys::SteamAPI_ISteamRemoteStorage_FileWrite(
                api,
                name.as_ptr(),
                data.as_ptr().cast(),
                data.len() as i32,
            )
        } {
            Ok(())
        } else {
            Err(Error::other("Steam Cloud write failed"))
        }
    }
    fn download(&self, slot: &str) -> io::Result<Vec<u8>> {
        let name = file(slot)?;
        let api = self.storage()?;
        // SAFETY: the client and CString stay alive. FileRead receives the buffer capacity.
        unsafe {
            if !sys::SteamAPI_ISteamRemoteStorage_FileExists(api, name.as_ptr()) {
                return Err(ErrorKind::NotFound.into());
            }
            let size = sys::SteamAPI_ISteamRemoteStorage_GetFileSize(api, name.as_ptr());
            if size <= 0 || size as usize > MAX_BYTES {
                return Err(Error::new(ErrorKind::InvalidData, "bad cloud save size"));
            }
            let mut bytes = vec![0; size as usize];
            if sys::SteamAPI_ISteamRemoteStorage_FileRead(
                api,
                name.as_ptr(),
                bytes.as_mut_ptr().cast(),
                size,
            ) != size
            {
                return Err(Error::other("Steam Cloud short read"));
            }
            Ok(bytes)
        }
    }
}
