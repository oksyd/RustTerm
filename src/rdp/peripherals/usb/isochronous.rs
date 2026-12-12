//! libusb exposes isochronous transfers only through its asynchronous API.
//! This device's private context is pumped on the existing peripheral worker.
use super::{Context, DeviceHandle, Fault, IO_TIMEOUT, IsoPacket, Speed, UsbContext};
use rusb::ffi::{self, constants::*};
use std::{
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// Windows exposes bytes per service interval, including transaction bits
/// in high-bandwidth USB 2.0 endpoint descriptors.
pub(super) fn capacity(raw: u16, speed: Speed, extra: &[u8]) -> Option<u16> {
    let size = raw & 0x07ff;
    let additional = raw >> 11;
    match speed {
        Speed::Full if (1..=1023).contains(&raw) => Some(raw),
        Speed::High if (1..=1024).contains(&size) && additional < 3 => {
            Some(size * (additional + 1))
        }
        Speed::Super | Speed::SuperPlus if (1..=1024).contains(&raw) => {
            superspeed_capacity(raw, extra)
        }
        _ => None,
    }
}

// Use the selected alternate's companion descriptor. A device-wide lookup by
// address can resolve the same endpoint on a different alternate setting.
fn superspeed_capacity(raw: u16, mut extra: &[u8]) -> Option<u16> {
    while let [len, kind, ..] = extra
        && *len >= 2
    {
        let (descriptor, rest) = extra.split_at_checked(usize::from(*len))?;
        if *kind == LIBUSB_DT_SS_ENDPOINT_COMPANION {
            // The SSP extended format (bit 7) has a separate 32-bit capacity.
            let [_, _, burst @ 0..=15, mult @ 0..=2, lo, hi] = descriptor else {
                return None;
            };
            let bytes = u16::from_le_bytes([*lo, *hi]);
            let maximum = raw * (u16::from(*burst) + 1) * (u16::from(*mult) + 1);
            return (1..=maximum).contains(&bytes).then_some(bytes);
        }
        extra = rest;
    }
    None
}

// libusb's WinUSB backend replaces each IN length with the distance to the
// next offset. Only the last descriptor uses actual_length as its length.
fn input_stride_valid(length: u32, capacity: u32, last: bool) -> bool {
    length == capacity || (last && length < capacity)
}

/// WinUsb_ReadIsochPipeAsap fills slots at MaximumBytesPerInterval strides.
/// Reject requests whose advertised layout would select bytes from other packets.
#[cfg(any(windows, test))]
pub(super) fn windows_input_layout(
    ep: super::Endpoint,
    high_speed: bool,
    mut slots: impl ExactSizeIterator<Item = u32>,
) -> bool {
    let per_frame = match (high_speed, ep.interval) {
        (true, interval @ 1..=4) => 8usize >> (interval - 1),
        (false, 1) => 1,
        _ => return false,
    };
    slots.len().is_multiple_of(per_frame) && slots.all(|len| len == u32::from(ep.packet))
}

fn status(code: i32) -> Result<(), Fault> {
    match code {
        LIBUSB_TRANSFER_COMPLETED => Ok(()),
        LIBUSB_TRANSFER_TIMED_OUT => Err(Fault::Timeout),
        LIBUSB_TRANSFER_CANCELLED => Err(Fault::Cancelled),
        LIBUSB_TRANSFER_STALL => Err(Fault::Stall),
        LIBUSB_TRANSFER_NO_DEVICE => Err(Fault::Disconnected),
        LIBUSB_TRANSFER_OVERFLOW => Err(Fault::Invalid),
        _ => Err(Fault::Failure),
    }
}

fn result(packet: &ffi::libusb_iso_packet_descriptor) -> Result<u32, Fault> {
    status(packet.status)?;
    if packet.actual_length > packet.length {
        return Err(Fault::Invalid);
    }
    Ok(packet.actual_length)
}

extern "system" fn complete(raw: *mut ffi::libusb_transfer) {
    // SAFETY: this is the only callback registered below. The worker does
    // not return or free the completion flag until this callback finishes.
    unsafe {
        (*(*raw).user_data.cast::<AtomicBool>()).store(true, Ordering::Release);
    }
}

struct Transfer<'a> {
    raw: NonNull<ffi::libusb_transfer>,
    context: &'a Context,
    completed: &'a AtomicBool,
    submitted: bool,
}

impl Transfer<'_> {
    /// The context belongs solely to the device worker. libusb invokes the
    /// callback synchronously on that thread from handle_events().
    fn drain(&mut self, mut cancel: bool) {
        let start = Instant::now();
        let mut cancelled = false;
        while self.submitted && !self.completed.load(Ordering::Acquire) {
            if !cancelled && (cancel || start.elapsed() >= IO_TIMEOUT) {
                // SAFETY: cancellation is asynchronous. Continue driving the
                // context until libusb returns ownership through the callback.
                unsafe {
                    ffi::libusb_cancel_transfer(self.raw.as_ptr());
                }
                cancelled = true;
            }
            if let Err(error) = self.context.handle_events(Some(Duration::from_millis(20)))
                && error != rusb::Error::Interrupted
            {
                cancel = true;
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        self.drain(true);
        // SAFETY: no submit succeeded, or the completion callback ran.
        unsafe {
            ffi::libusb_free_transfer(self.raw.as_ptr());
        }
    }
}

pub(super) fn transfer(
    handle: &DeviceHandle<Context>,
    endpoint: u8,
    packets: &mut [IsoPacket],
    data: &mut [u8],
) -> Result<u32, Fault> {
    let count = i32::try_from(packets.len()).map_err(|_| Fault::Invalid)?;
    let len = i32::try_from(data.len()).map_err(|_| Fault::Invalid)?;
    if !(1..=1024).contains(&count)
        || len == 0
        || packets.iter().map(|p| u64::from(p.capacity())).sum::<u64>() != data.len() as u64
    {
        return Err(Fault::Invalid);
    }
    // SAFETY: libusb allocates storage for exactly count trailing descriptors.
    // The guard drains every successful submission before borrowed handle/data
    // leave scope. Neither libusb auto-free flag is set.
    let raw = NonNull::new(unsafe { ffi::libusb_alloc_transfer(count) }).ok_or(Fault::Failure)?;
    let completed = AtomicBool::new(false);
    let mut transfer = Transfer {
        raw,
        context: handle.context(),
        completed: &completed,
        submitted: false,
    };
    let raw = raw.as_ptr();
    // SAFETY: the allocated transfer, buffer and flag are valid until drop.
    // addr_of_mut! avoids manufacturing a reference to a flexible array member.
    let (descriptors, submitted) = unsafe {
        ffi::libusb_fill_iso_transfer(
            raw,
            handle.as_raw(),
            endpoint,
            data.as_mut_ptr(),
            len,
            count,
            complete,
            ptr::from_ref(transfer.completed).cast_mut().cast(),
            IO_TIMEOUT.as_millis() as u32,
        );
        let descriptors =
            ptr::addr_of_mut!((*raw).iso_packet_desc).cast::<ffi::libusb_iso_packet_descriptor>();
        for (index, slot) in packets.iter().enumerate() {
            (*descriptors.add(index)).length = slot.capacity();
        }
        (descriptors, ffi::libusb_submit_transfer(raw))
    };
    match submitted {
        LIBUSB_SUCCESS => transfer.submitted = true,
        LIBUSB_ERROR_NO_DEVICE => return Err(Fault::Disconnected),
        LIBUSB_ERROR_INVALID_PARAM => return Err(Fault::Invalid),
        LIBUSB_ERROR_NOT_SUPPORTED => return Err(Fault::Unsupported),
        _ => return Err(Fault::Failure),
    }
    transfer.drain(false);
    // SAFETY: the callback has completed. The trailing array is still live.
    unsafe {
        status((*raw).status)?;
        let last = packets.len() - 1;
        for (index, slot) in packets.iter_mut().enumerate() {
            let packet = &*descriptors.add(index);
            if endpoint & 128 != 0
                && !input_stride_valid(packet.length, slot.capacity(), index == last)
            {
                // Any later sample would be read at an unverified offset.
                return Err(Fault::Invalid);
            }
            slot.complete(result(packet));
        }
    }
    // libusb schedules ASAP and does not return a controller frame number.
    Ok(0)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winusb_in_requires_whole_frames_and_cannot_remap_offsets() {
        use rustrdp::usb::{Endpoint, PipeType};
        let ep = Endpoint {
            address: 129,
            kind: PipeType::Isochronous,
            packet: 64,
            interval: 2,
        };
        assert!(windows_input_layout(ep, true, [64; 4].into_iter()));
        assert!(!windows_input_layout(ep, true, [64; 3].into_iter()));
        assert!(!windows_input_layout(
            ep,
            true,
            [64, 64, 32, 64].into_iter()
        ));
        assert!(!windows_input_layout(
            Endpoint { interval: 16, ..ep },
            true,
            [64; 4].into_iter()
        ));
        assert!(windows_input_layout(
            Endpoint { interval: 1, ..ep },
            false,
            [64].into_iter()
        ));
    }

    #[test]
    fn decode_physical_endpoint_capacity_before_advertising_the_pipe() {
        assert_eq!(capacity(1024 | (2 << 11), Speed::High, &[]), Some(3072));
        assert_eq!(capacity(1024 | (3 << 11), Speed::High, &[]), None);
        assert_eq!(capacity(1023, Speed::Full, &[]), Some(1023));
        assert_eq!(capacity(1024, Speed::Full, &[]), None);
        assert_eq!(capacity(8, Speed::Low, &[]), None);
        assert_eq!(capacity(0, Speed::High, &[]), None);
    }

    #[test]
    fn superspeed_uses_the_selected_alternates_bytes_per_interval() {
        // Microsoft's SuperSpeed example caps a 49,152-byte interval at 45,000.
        let extra = [3, 0x25, 1, 6, 0x30, 15, 2, 0xc8, 0xaf];
        for speed in [Speed::Super, Speed::SuperPlus] {
            assert_eq!(capacity(1024, speed, &extra), Some(45_000));
            assert_eq!(capacity(1024, speed, &[6, 0x30, 2, 0, 0, 12]), Some(3072));
            for end in 0..extra.len() {
                assert_eq!(capacity(1024, speed, &extra[..end]), None);
            }
        }
    }

    #[test]
    fn superspeed_rejects_malformed_or_unsupported_companions() {
        for extra in [
            [0, 0x25, 0, 0, 1, 0],
            [6, 0x30, 0, 0, 0, 0],
            [6, 0x30, 0, 0, 1, 4],
            [6, 0x30, 16, 0, 1, 0],
            [6, 0x30, 15, 3, 1, 0],
            [6, 0x30, 15, 0x80, 1, 0],
        ] {
            assert_eq!(capacity(1024, Speed::SuperPlus, &extra), None);
        }
    }

    #[test]
    fn input_completion_checks_each_offset_but_permits_a_short_final_packet() {
        assert!(input_stride_valid(64, 64, false));
        assert!(input_stride_valid(8, 64, true));
        assert!(!input_stride_valid(8, 64, false));
        assert!(!input_stride_valid(65, 64, true));
    }

    #[test]
    fn libusb_packet_results_reject_overrun_and_failed_bytes_individually() {
        let packet = |length, actual_length, status| ffi::libusb_iso_packet_descriptor {
            length,
            actual_length,
            status,
        };
        assert_eq!(result(&packet(8, 4, LIBUSB_TRANSFER_COMPLETED)).unwrap(), 4);
        assert!(matches!(
            result(&packet(8, 4, LIBUSB_TRANSFER_ERROR)),
            Err(Fault::Failure)
        ));
        assert!(matches!(
            result(&packet(8, 0, LIBUSB_TRANSFER_NO_DEVICE)),
            Err(Fault::Disconnected)
        ));
        assert!(matches!(
            result(&packet(8, 4, LIBUSB_TRANSFER_STALL)),
            Err(Fault::Stall)
        ));
        assert!(matches!(
            result(&packet(8, 0, LIBUSB_TRANSFER_CANCELLED)),
            Err(Fault::Cancelled)
        ));
        assert!(matches!(
            result(&packet(8, 9, LIBUSB_TRANSFER_COMPLETED)),
            Err(Fault::Invalid)
        ));
    }
}
