use myshelltool_core::SecretCodec;

pub(crate) struct DpapiCodec;

impl SecretCodec for DpapiCodec {
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        #[cfg(windows)]
        {
            windows::transform(plaintext, true)
                .ok_or_else(|| "Windows DPAPI 加密失败，未保存凭据。".into())
        }
        #[cfg(not(windows))]
        {
            let _ = plaintext;
            Err("此平台不支持 Windows DPAPI，未保存凭据。".into())
        }
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        #[cfg(windows)]
        {
            windows::transform(ciphertext, false)
                .ok_or_else(|| "Windows DPAPI 无法解密此凭据。".into())
        }
        #[cfg(not(windows))]
        {
            let _ = ciphertext;
            Err("此平台不支持 Windows DPAPI，无法读取本机凭据。".into())
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::{ptr, slice};

    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    use zeroize::Zeroize;

    struct ProtectedBlob(CRYPT_INTEGER_BLOB);

    impl Drop for ProtectedBlob {
        fn drop(&mut self) {
            if self.0.pbData.is_null() {
                return;
            }
            // Successful DPAPI calls return a writable LocalAlloc blob. Clear
            // its native memory (including any decrypted bytes) before freeing.
            unsafe {
                slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize).zeroize();
                LocalFree(self.0.pbData.cast());
            }
        }
    }

    pub(super) fn transform(bytes: &[u8], encrypt: bool) -> Option<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(bytes.len()).ok()?,
            pbData: bytes.as_ptr().cast_mut(),
        };
        let mut result = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        // DPAPI takes a read-only input blob. With no LOCAL_MACHINE flag, it
        // uses the current Windows user. The UI flag keeps failures noninteractive.
        let success = unsafe {
            if encrypt {
                CryptProtectData(
                    &input,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut result,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut result,
                )
            }
        };
        if success == 0 {
            return None;
        }
        let output = ProtectedBlob(result);
        if output.0.pbData.is_null() || output.0.cbData == 0 {
            return None;
        }
        // The output stays valid until ProtectedBlob frees it after the copy.
        Some(unsafe { slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) }.to_vec())
    }
}
