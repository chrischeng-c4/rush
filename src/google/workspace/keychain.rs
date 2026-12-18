//! The generic-password items gws keeps in the macOS keychain. Security and
//! CoreFoundation are loaded on first use, so no other command pays for them.
use std::ffi::{c_char, c_void, CStr};
use std::ptr::null_mut;

type Ref = *mut c_void;
type Status = i32;
const NOT_FOUND: Status = -25300;

struct Security {
    allow_interaction: unsafe extern "C" fn(u8) -> Status,
    find: unsafe extern "C" fn(
        Ref,
        u32,
        *const c_char,
        u32,
        *const c_char,
        *mut u32,
        *mut *mut c_void,
        *mut Ref,
    ) -> Status,
    free: unsafe extern "C" fn(*mut c_void, *mut c_void) -> Status,
    add: unsafe extern "C" fn(
        Ref,
        u32,
        *const c_char,
        u32,
        *const c_char,
        u32,
        *const c_void,
        *mut Ref,
    ) -> Status,
}

unsafe fn symbol<T>(handle: *mut c_void, name: &CStr) -> Option<T> {
    let sym = libc::dlsym(handle, name.as_ptr());
    (!sym.is_null()).then(|| std::mem::transmute_copy(&sym))
}

fn library() -> Option<*mut c_void> {
    let path = c"/System/Library/Frameworks/Security.framework/Security";
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    (!handle.is_null()).then_some(handle)
}

fn security() -> Option<Security> {
    let lib = library()?;
    unsafe {
        Some(Security {
            allow_interaction: symbol(lib, c"SecKeychainSetUserInteractionAllowed")?,
            find: symbol(lib, c"SecKeychainFindGenericPassword")?,
            free: symbol(lib, c"SecKeychainItemFreeContent")?,
            add: symbol(lib, c"SecKeychainAddGenericPassword")?,
        })
    }
}

/// `keychain` null means the user's search list, as the original uses.
pub(super) struct Keychain {
    pub keychain: Ref,
    pub service: &'static str,
    pub account: String,
    /// Whether macOS may ask the user to authorize the access. Never true
    /// for a caller that cannot answer the dialog.
    pub interactive: bool,
}

impl super::store::Keyring for Keychain {
    fn get(&self) -> Result<Option<Vec<u8>>, ()> {
        let api = security().ok_or(())?;
        let (mut len, mut data) = (0u32, null_mut());
        unsafe {
            (api.allow_interaction)(u8::from(self.interactive));
            let status = (api.find)(
                self.keychain,
                self.service.len() as u32,
                self.service.as_ptr().cast(),
                self.account.len() as u32,
                self.account.as_ptr().cast(),
                &mut len,
                &mut data,
                null_mut(),
            );
            match status {
                0 => {
                    let value = std::slice::from_raw_parts(data.cast::<u8>(), len as usize);
                    let value = value.to_vec();
                    (api.free)(null_mut(), data);
                    Ok(Some(value))
                }
                NOT_FOUND => Ok(None),
                _ => Err(()),
            }
        }
    }

    /// A new item only: an existing one is an error, never replaced.
    fn add(&self, value: &[u8]) -> Result<(), ()> {
        let api = security().ok_or(())?;
        let status = unsafe {
            (api.allow_interaction)(u8::from(self.interactive));
            (api.add)(
                self.keychain,
                self.service.len() as u32,
                self.service.as_ptr().cast(),
                self.account.len() as u32,
                self.account.as_ptr().cast(),
                value.len() as u32,
                value.as_ptr().cast(),
                null_mut(),
            )
        };
        (status == 0).then_some(()).ok_or(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::store::Keyring;
    use super::*;

    /// A keychain file of its own: the user's keychain items are never read
    /// or written, and it is deleted again.
    struct Temporary {
        keychain: Ref,
        dir: std::path::PathBuf,
    }

    impl Temporary {
        fn new(tag: &str) -> Self {
            type Create = unsafe extern "C" fn(
                *const c_char,
                u32,
                *const c_void,
                u8,
                Ref,
                *mut Ref,
            ) -> Status;
            let dir =
                std::env::temp_dir().join(format!("rush-gws38-kc-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = std::ffi::CString::new(dir.join("t.keychain").to_str().unwrap()).unwrap();
            let mut keychain = null_mut();
            unsafe {
                let create: Create = symbol(library().unwrap(), c"SecKeychainCreate").unwrap();
                assert_eq!(
                    create(
                        path.as_ptr(),
                        4,
                        b"test".as_ptr().cast(),
                        0,
                        null_mut(),
                        &mut keychain
                    ),
                    0
                );
            }
            Temporary { keychain, dir }
        }

        fn item(&self, account: &str) -> Keychain {
            Keychain {
                keychain: self.keychain,
                service: "gws-cli",
                account: account.into(),
                interactive: false,
            }
        }
    }

    impl Drop for Temporary {
        fn drop(&mut self) {
            unsafe {
                let delete: unsafe extern "C" fn(Ref) -> Status =
                    symbol(library().unwrap(), c"SecKeychainDelete").unwrap();
                delete(self.keychain);
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn items_are_read_and_never_prompt_a_non_interactive_caller() {
        let temp = Temporary::new("read");
        assert_eq!(temp.item("probe").get(), Ok(None));
        // One item any program may read, one that only another program may,
        // as an item written by gws is: that lookup must fail at once
        // instead of opening a dialog.
        for (account, access) in [
            ("probe", &["-A"][..]),
            ("other-app", &["-T", "/usr/bin/true"]),
        ] {
            let added = std::process::Command::new("/usr/bin/security")
                .args(["add-generic-password", "-s", "gws-cli", "-a", account])
                .args(["-w", "a-fake-key"])
                .args(access)
                .arg(temp.dir.join("t.keychain"))
                .status()
                .unwrap();
            assert!(added.success());
        }
        assert_eq!(temp.item("probe").get(), Ok(Some(b"a-fake-key".to_vec())));
        assert_eq!(temp.item("someone-else").get(), Ok(None));
        let started = std::time::Instant::now();
        assert_eq!(temp.item("other-app").get(), Err(()));
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn a_new_item_is_added_once() {
        let temp = Temporary::new("add");
        let item = temp.item("new");
        assert_eq!(item.add(b"first"), Ok(()));
        assert_eq!(item.get(), Ok(Some(b"first".to_vec())));
        assert_eq!(item.add(b"second"), Err(()));
        assert_eq!(item.get(), Ok(Some(b"first".to_vec())));
    }
}
