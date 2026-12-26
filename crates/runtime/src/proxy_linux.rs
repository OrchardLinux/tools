//! Linux through m1n1's proxy: the kernel, device tree and initramfs
//! written into a running m1n1 and started from there, as m1n1's own
//! proxyclient/tools/linux.py does. Only the proxy's stable calls are used,
//! so any m1n1 that runs on the device will do (`orchard run --proxy`, and
//! an install from the m1n1 the device waits in).
use orchard_cache::{Code, Context, Error, Result};
use orchard_device::deadline::Deadline;
use orchard_device::host::M1n1Proxy;
use orchard_device::session::Session;
use orchard_device::usb;
use orchard_usb::{Host, Mode};
use std::time::Duration;

/// The kernel, device tree and initramfs through m1n1's proxy, and the
/// start of Linux from there: for what is too large for the route's upload.
#[allow(clippy::too_many_arguments)]
pub fn start(
    session: &mut Session<Host>,
    deadline: &Deadline,
    say: &dyn Fn(&str),
    kernel: &[u8],
    compressed: bool,
    dtb: &[u8],
    initramfs: &[u8],
    bootargs: Option<&str>,
) -> Result<()> {
    say("Waiting for the m1n1 proxy");
    session.wait_for(Mode::M1n1, deadline.left()?)?;
    // The USB device appears before the system has attached its serial driver.
    let mut proxy = loop {
        match session.m1n1() {
            Ok(proxy) => break proxy,
            Err(error) if error.code == Code::Usb => {
                deadline.sleep(Duration::from_millis(200)).context("waiting for the m1n1 serial port")?;
                session.wait_for(Mode::M1n1, deadline.left()?)?;
            }
            Err(error) => return Err(error),
        }
    };
    proxy.ping(deadline.left()?).map_err(usb::error)?;

    // Match proxyclient/tools/linux.py: leave 128 MiB for m1n1, then use
    // a separate 1 GiB host-managed heap. Reserve 512 MiB for the kernel
    // so decompression cannot overwrite the DTB or initramfs.
    let heap = call(&mut proxy, deadline, HEAPBLOCK_ALLOC, &[0])? + (128 << 20);
    call(&mut proxy, deadline, HEAPBLOCK_SET_LIMIT, &[heap])?;
    let mut next = heap;
    let mut allocate = |alignment: u64, size: usize| -> Result<u64> {
        let address = next.next_multiple_of(alignment);
        next = address
            .checked_add(size as u64)
            .filter(|end| *end <= heap + (1 << 30))
            .ok_or_else(|| invalid("Linux files exceed the 1 GiB proxy upload area"))?;
        Ok(address)
    };
    let kernel_capacity = 512 << 20;
    if kernel.len() > kernel_capacity {
        return Err(invalid("kernel exceeds 512 MiB"));
    }
    let kernel_address = allocate(2 << 20, kernel_capacity)?;
    let upload_address = if compressed {
        allocate(64, kernel.len())?
    } else {
        kernel_address
    };
    let dtb_address = allocate(64, dtb.len())?;
    let initramfs_address = allocate(65536, initramfs.len())?;

    say("Uploading the kernel through m1n1");
    proxy
        .write(upload_address, &kernel, deadline.left()?)
        .map_err(usb::error)?;
    say("Uploading the Linux device tree");
    proxy
        .write(dtb_address, &dtb, deadline.left()?)
        .map_err(usb::error)?;
    say("Uploading the initramfs");
    proxy
        .write(initramfs_address, &initramfs, deadline.left()?)
        .map_err(usb::error)?;
    call(
        &mut proxy,
        deadline,
        KBOOT_SET_INITRD,
        &[initramfs_address, initramfs.len() as u64],
    )?;

    if let Some(bootargs) = &bootargs {
        let name = b"bootargs\0";
        let value = [bootargs.as_bytes(), &[0]].concat();
        let name_address = allocate(8, name.len())?;
        let value_address = allocate(8, value.len())?;
        proxy
            .write(name_address, name, deadline.left()?)
            .map_err(usb::error)?;
        proxy
            .write(value_address, &value, deadline.left()?)
            .map_err(usb::error)?;
        if (call(
            &mut proxy,
            deadline,
            KBOOT_SET_CHOSEN,
            &[name_address, value_address],
        )? as i64)
            < 0
        {
            return Err(invalid("m1n1 could not set the Linux boot arguments"));
        }
    }

    say("Preparing Linux in m1n1");
    call(&mut proxy, deadline, CPUFREQ_INIT, &[])?;
    call(&mut proxy, deadline, SMP_START_SECONDARIES, &[])?;
    if call(&mut proxy, deadline, KBOOT_PREPARE_DT, &[dtb_address])? != 0 {
        return Err(Error::new(
            Code::Usb,
            "m1n1 could not prepare the Linux device tree",
        ));
    }
    let kernel_size = if compressed {
        say("Decompressing the kernel in m1n1");
        let size = call(
            &mut proxy,
            deadline,
            GZDEC,
            &[
                upload_address,
                kernel.len() as u64,
                kernel_address,
                kernel_capacity as u64,
            ],
        )?;
        if size == 0 || size > kernel_capacity as u64 {
            return Err(invalid("m1n1 could not decompress the kernel"));
        }
        size
    } else {
        kernel.len() as u64
    };
    call(
        &mut proxy,
        deadline,
        DC_CVAU,
        &[kernel_address, kernel_size],
    )?;
    call(
        &mut proxy,
        deadline,
        IC_IVAU,
        &[kernel_address, kernel_size],
    )?;
    say("Starting Linux");
    call(&mut proxy, deadline, KBOOT_BOOT, &[kernel_address])?;
    Ok(())
}

// Stable m1n1 proxy opcodes from src/proxy.h.
const IC_IVAU: u64 = 0x302;
const DC_CVAU: u64 = 0x309;
const GZDEC: u64 = 0x401;
const SMP_START_SECONDARIES: u64 = 0x500;
const HEAPBLOCK_ALLOC: u64 = 0x600;
const HEAPBLOCK_SET_LIMIT: u64 = 0x604;
const KBOOT_BOOT: u64 = 0x700;
const KBOOT_SET_CHOSEN: u64 = 0x701;
const KBOOT_SET_INITRD: u64 = 0x702;
const KBOOT_PREPARE_DT: u64 = 0x703;
const CPUFREQ_INIT: u64 = 0x1300;

/// One proxy call; what m1n1 printed meanwhile (its own view of the
/// device tree, the memory and the start) goes to the run log.
fn call(proxy: &mut Box<dyn M1n1Proxy>, deadline: &Deadline, operation: u64, args: &[u64]) -> Result<u64> {
    let result = proxy.call(operation, args, deadline.left()?).map_err(usb::error);
    let printed = proxy.take_console();
    for line in String::from_utf8_lossy(&printed).lines().filter(|l| !l.trim().is_empty()) {
        orchard_cache::note!("m1n1: {line}");
    }
    result
}

fn invalid(message: &str) -> Error {
    Error::new(Code::InvalidInput, message)
}
