//! The I/O registry read through IOKit itself, for an iPhone as the host:
//! iOS has the same registry as macOS but no `ioreg` to print it. What this
//! returns has the shape of `ioreg -a -l -r -c CLASS`, with only the
//! properties Orchard looks at, so one parser reads both.
use plist::{Dictionary, Value};
use std::ffi::{c_char, c_void, CStr, CString};

type Object = u32;
type CfRef = *const c_void;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> CfRef;
    fn IOServiceGetMatchingServices(port: u32, matching: CfRef, iterator: *mut Object) -> i32;
    fn IOIteratorNext(iterator: Object) -> Object;
    fn IOObjectRelease(object: Object) -> i32;
    fn IOObjectGetClass(object: Object, name: *mut c_char) -> i32;
    fn IORegistryEntryCreateCFProperty(entry: Object, key: CfRef, allocator: CfRef, options: u32) -> CfRef;
    fn IORegistryEntryGetChildIterator(entry: Object, plane: *const c_char, iterator: *mut Object) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(object: CfRef);
    fn CFGetTypeID(object: CfRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFStringCreateWithCString(allocator: CfRef, text: *const c_char, encoding: u32) -> CfRef;
    fn CFStringGetCString(string: CfRef, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFNumberGetValue(number: CfRef, kind: isize, value: *mut c_void) -> u8;
}

const UTF8: u32 = 0x0800_0100;
const SINT64: isize = 4;
const PLANE: &CStr = c"IOService";
/// Deeper than any device with its functions hangs; ends a loop for sure.
const DEPTH: usize = 32;

/// The properties the parsers in [`crate::serial_port::registry`] read.
const KEYS: [&str; 11] = [
    "BSD Name",
    "IOCalloutDevice",
    "USB Address",
    "USB Product Name",
    "USB Serial Number",
    "UsbEnumerationState",
    "bInterfaceNumber",
    "idProduct",
    "idVendor",
    "kUSBSerialNumberString",
    "locationID",
];

/// An IOKit object this owns.
struct Owned(Object);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: releases the one reference this holds.
        unsafe { IOObjectRelease(self.0) };
    }
}

impl Owned {
    /// The objects an iterator has left.
    fn all(&self) -> impl Iterator<Item = Owned> + '_ {
        std::iter::from_fn(|| {
            // SAFETY: `self` is an iterator; the object it gives is ours.
            let next = unsafe { IOIteratorNext(self.0) };
            (next != 0).then_some(Owned(next))
        })
    }

    fn class(&self) -> Option<String> {
        // io_name_t is 128 bytes.
        let mut name = [0 as c_char; 128];
        // SAFETY: the buffer is as large as IOKit's io_name_t.
        let read = unsafe { IOObjectGetClass(self.0, name.as_mut_ptr()) };
        // SAFETY: on success the buffer holds a NUL-terminated name.
        (read == 0).then(|| unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned())
    }

    fn property(&self, key: &str) -> Option<Value> {
        let key = CString::new(key).ok()?;
        // SAFETY: every object made here is released once, and the value's
        // type is checked before it is read as that type.
        unsafe {
            let name = CFStringCreateWithCString(std::ptr::null(), key.as_ptr(), UTF8);
            if name.is_null() {
                return None;
            }
            let value = IORegistryEntryCreateCFProperty(self.0, name, std::ptr::null(), 0);
            CFRelease(name);
            if value.is_null() {
                return None;
            }
            let read = if CFGetTypeID(value) == CFNumberGetTypeID() {
                let mut number = 0i64;
                let read = CFNumberGetValue(value, SINT64, (&raw mut number).cast()) != 0;
                // As ioreg prints them: never negative.
                read.then(|| Value::from(number as u64))
            } else if CFGetTypeID(value) == CFStringGetTypeID() {
                let mut text = [0 as c_char; 1024];
                let read = CFStringGetCString(value, text.as_mut_ptr(), text.len() as isize, UTF8) != 0;
                read.then(|| Value::from(CStr::from_ptr(text.as_ptr()).to_string_lossy().into_owned()))
            } else {
                None
            };
            CFRelease(value);
            read
        }
    }

    /// This entry with everything below it.
    fn tree(&self, depth: usize) -> Value {
        let mut node = Dictionary::new();
        if let Some(class) = self.class() {
            node.insert("IOObjectClass".into(), class.into());
        }
        for key in KEYS {
            if let Some(value) = self.property(key) {
                node.insert(key.into(), value);
            }
        }
        let mut children = 0;
        // SAFETY: writes the iterator, which `Owned` then releases.
        if depth > 0 && unsafe { IORegistryEntryGetChildIterator(self.0, PLANE.as_ptr(), &mut children) } == 0 {
            let children: Vec<Value> = Owned(children).all().map(|child| child.tree(depth - 1)).collect();
            if !children.is_empty() {
                node.insert("IORegistryEntryChildren".into(), Value::Array(children));
            }
        }
        Value::Dictionary(node)
    }
}

/// Every service of `class`, each with all that hangs below it. The error is
/// IOKit's code.
pub(crate) fn services(class: &CStr) -> Result<Value, i32> {
    let mut found = 0;
    // SAFETY: IOServiceGetMatchingServices takes over the matching
    // dictionary; the iterator it writes is released by `Owned`.
    let code = unsafe {
        let matching = IOServiceMatching(class.as_ptr());
        if matching.is_null() {
            return Err(-1);
        }
        IOServiceGetMatchingServices(0, matching, &mut found)
    };
    if code != 0 {
        return Err(code);
    }
    // Nothing of that class: some systems give no iterator at all.
    if found == 0 {
        return Ok(Value::Array(Vec::new()));
    }
    Ok(Value::Array(Owned(found).all().map(|service| service.tree(DEPTH)).collect()))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn get<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
        node.as_dictionary()?.get(key)
    }

    #[test]
    fn a_service_has_its_class_and_properties() {
        // Every Mac has its loopback-free Ethernet-like interfaces (Wi-Fi).
        let found = services(c"IONetworkInterface").unwrap();
        let names: Vec<&str> = found.as_array().unwrap().iter().filter_map(|n| get(n, "BSD Name")?.as_string()).collect();
        assert!(names.iter().any(|n| n.starts_with("en")), "{names:?}");
        assert!(found.as_array().unwrap().iter().all(|n| get(n, "IOObjectClass").is_some()));
    }

    #[test]
    fn what_hangs_below_a_service_comes_with_it() {
        let found = services(c"IOPlatformExpertDevice").unwrap();
        let root = &found.as_array().unwrap()[0];
        assert!(!get(root, "IORegistryEntryChildren").unwrap().as_array().unwrap().is_empty());
    }

    #[test]
    fn a_class_nothing_has_gives_an_empty_list() {
        assert_eq!(services(c"OrchardNoSuchClass").unwrap(), Value::Array(Vec::new()));
    }

    /// The same USB devices, by their place, as `ioreg` prints.
    #[test]
    fn it_sees_the_devices_ioreg_sees() {
        fn places(node: &Value, out: &mut Vec<u64>) {
            if get(node, "IOObjectClass").and_then(Value::as_string) == Some("IOUSBHostDevice") {
                out.extend(get(node, "locationID").and_then(Value::as_unsigned_integer));
            }
            for child in get(node, "IORegistryEntryChildren").and_then(Value::as_array).into_iter().flatten() {
                places(child, out);
            }
        }
        let all = |tree: &Value| {
            let mut out = Vec::new();
            tree.as_array().unwrap().iter().for_each(|n| places(n, &mut out));
            out.sort();
            out.dedup();
            out
        };
        let ours = services(c"IOUSBHostDevice").unwrap();
        let ioreg = crate::serial_port::registry::read().unwrap();
        assert_eq!(all(&ours), all(&ioreg));
    }
}
