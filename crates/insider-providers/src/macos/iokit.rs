//! Owned IOKit objects and CF property reads; every object is released on drop.

use std::ffi::{CStr, CString, c_char};

use core_foundation::base::{CFType, TCFType, kCFAllocatorDefault};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use io_kit_sys::types::{io_iterator_t, io_object_t};

/// The default main port (`MACH_PORT_NULL` selects it).
const MAIN_PORT: mach2::port::mach_port_t = 0;
pub const DEVICE_TREE_PLANE: &CStr = c"IODeviceTree";
pub const SERVICE_PLANE: &CStr = c"IOService";

/// An IOKit object reference, released on drop.
pub struct IoObject(io_object_t);

impl Drop for IoObject {
    fn drop(&mut self) {
        // SAFETY: we own one reference to this non-null object.
        unsafe {
            io_kit_sys::IOObjectRelease(self.0);
        }
    }
}

impl IoObject {
    fn from_raw(obj: io_object_t) -> Option<Self> {
        (obj != 0).then_some(IoObject(obj))
    }

    /// A registry property, owned (create rule).
    pub fn property(&self, key: &str) -> Option<CFType> {
        let key = CFString::new(key);
        // SAFETY: `self.0` is a live registry entry and `key` a valid CFString; the result follows the create rule.
        let raw = unsafe {
            io_kit_sys::IORegistryEntryCreateCFProperty(self.0, key.as_concrete_TypeRef(), kCFAllocatorDefault, 0)
        };
        // SAFETY: a non-null result is an owned CF object.
        (!raw.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(raw) })
    }

    pub fn conforms_to(&self, class: &CStr) -> bool {
        // SAFETY: `self.0` is live and `class` NUL-terminated.
        unsafe { io_kit_sys::IOObjectConformsTo(self.0, class.as_ptr()) != 0 }
    }

    /// Children in `plane`.
    pub fn children(&self, plane: &CStr) -> IoIter {
        let mut it: io_iterator_t = 0;
        // SAFETY: `self.0` is live, `plane` NUL-terminated, `it` a valid out pointer.
        let rc = unsafe { io_kit_sys::IORegistryEntryGetChildIterator(self.0, plane.as_ptr(), &mut it) };
        IoIter(if rc == 0 { it } else { 0 })
    }

    pub fn parent(&self, plane: &CStr) -> Option<IoObject> {
        let mut parent: io_object_t = 0;
        // SAFETY: `self.0` is live, `parent` a valid out pointer; the result is retained for us.
        let rc = unsafe { io_kit_sys::IORegistryEntryGetParentEntry(self.0, plane.as_ptr(), &mut parent) };
        if rc == 0 { IoObject::from_raw(parent) } else { None }
    }
}

/// An owned IOKit iterator yielding owned objects.
pub struct IoIter(io_iterator_t);

impl Iterator for IoIter {
    type Item = IoObject;
    fn next(&mut self) -> Option<IoObject> {
        if self.0 == 0 {
            return None;
        }
        // SAFETY: `self.0` is a live iterator; each returned object is owned by the caller.
        IoObject::from_raw(unsafe { io_kit_sys::IOIteratorNext(self.0) })
    }
}

impl Drop for IoIter {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: we own the iterator reference.
            unsafe {
                io_kit_sys::IOObjectRelease(self.0);
            }
        }
    }
}

/// Services matching an IOKit class name.
pub fn matching_services(class: &CStr) -> Option<IoIter> {
    // SAFETY: `class` is NUL-terminated; the returned dictionary is consumed by the next call.
    let matching = unsafe { io_kit_sys::IOServiceMatching(class.as_ptr()) };
    if matching.is_null() {
        return None;
    }
    let mut it: io_iterator_t = 0;
    // SAFETY: consumes one reference to `matching` (even on failure); `it` is a valid out pointer.
    let rc = unsafe { io_kit_sys::IOServiceGetMatchingServices(MAIN_PORT, matching, &mut it) };
    (rc == 0).then_some(IoIter(it))
}

/// A registry entry by path, e.g. `IODeviceTree:/cpus`.
pub fn entry_from_path(path: &CStr) -> Option<IoObject> {
    // SAFETY: `path` is NUL-terminated and not written to despite the `*mut` signature.
    let obj = unsafe { io_kit_sys::IORegistryEntryFromPath(MAIN_PORT, path.as_ptr() as *mut c_char) };
    IoObject::from_raw(obj)
}

/// The IOMedia service with a BSD name such as `disk3s1s1`.
pub fn media_for_bsd(bsd: &str) -> Option<IoObject> {
    let name = CString::new(bsd).ok()?;
    // SAFETY: `name` is NUL-terminated; the returned dictionary is consumed by the next call.
    let matching = unsafe { io_kit_sys::IOBSDNameMatching(MAIN_PORT, 0, name.as_ptr()) };
    if matching.is_null() {
        return None;
    }
    // SAFETY: consumes the one reference to `matching`; the returned service is owned by us.
    IoObject::from_raw(unsafe { io_kit_sys::IOServiceGetMatchingService(MAIN_PORT, matching) })
}

/// A value of an untyped CF dictionary, retained.
pub fn dict_get(dict: &CFDictionary, key: &str) -> Option<CFType> {
    let key = CFString::new(key);
    let raw = dict.find(key.as_CFTypeRef())?;
    // SAFETY: the dictionary holds a live CF object at this key; get rule retains it.
    (!raw.is_null()).then(|| unsafe { CFType::wrap_under_get_rule(*raw) })
}

pub fn as_dict(v: CFType) -> Option<CFDictionary> {
    v.downcast_into::<CFDictionary>()
}

pub fn as_i64(v: &CFType) -> Option<i64> {
    v.downcast::<CFNumber>().and_then(|n| n.to_i64())
}

pub fn as_string(v: &CFType) -> Option<String> {
    v.downcast::<CFString>().map(|s| s.to_string().trim().to_string())
}

pub fn as_bool(v: &CFType) -> Option<bool> {
    v.downcast::<CFBoolean>().map(bool::from)
}
