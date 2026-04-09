// tests/can_recvmmsg_batch_test.rs

use libc::*;
use nix::errno::Errno;
use nix::sys::socket::{
    ControlMessageOwned, MsgFlags, MultiHeaders, RecvMsg, SockaddrStorage, recvmmsg,
};
use std::ffi::CString;
use std::io::IoSliceMut;
use std::mem;
use std::process::Command;
use std::thread;
use std::time::Duration;

/// Number of CAN frames to receive per batch
const BATCH: usize = 16;
/// Total number of test frames we expect to receive
const TEST_FRAMES: usize = 50;

/// Test receiving multiple CAN frames in batch using `recvmmsg`
#[test]
fn test_recvmmsg_batch_receive_multiple_frames() {
    // Open a raw CAN socket bound to "vcan0"
    let fd = open_can_socket("vcan0");
    // Enable receiving nanosecond-resolution timestamps on each frame
    enable_timestamp(fd);

    // Spawn a background thread to send test frames using `cangen`
    thread::spawn(|| {
        thread::sleep(Duration::from_millis(100)); // wait a short moment to ensure socket is ready

        Command::new("cangen")
            .args([
                "vcan0", // virtual CAN interface
                "-I",
                "123", // CAN ID
                "-L",
                "8", // DLC (data length)
                "-D",
                "1122334455667788", // 8-byte payload
                "-n",
                "50", // number of frames
                "-g",
                "0", // no interval (send as fast as possible)
            ])
            .status()
            .expect("failed to run cangen");
    });

    let mut total_received = 0;
    // Preallocate an array of CAN frames for batch reception
    let mut frames: [can_frame; BATCH] = unsafe { mem::zeroed() };
    let start = std::time::Instant::now();
    let mut batch_no: usize = 0;

    // Allocate enough space for control messages (timestamps)
    let cmsg_space = nix::cmsg_space!(nix::sys::time::TimeSpec);
    let mut headers: MultiHeaders<SockaddrStorage> =
        MultiHeaders::preallocate(BATCH, Some(cmsg_space));

    // Main reception loop: exit once we receive all expected frames
    while total_received < TEST_FRAMES {
        // Prepare IoSliceMut for each frame in the batch
        let mut iovecs: Vec<[IoSliceMut<'_>; 1]> = frames
            .iter_mut()
            .map(|frame| {
                // Convert each `can_frame` into a mutable byte slice
                let frame_bytes = unsafe {
                    std::slice::from_raw_parts_mut(
                        (frame as *mut can_frame) as *mut u8,
                        mem::size_of::<can_frame>(),
                    )
                };
                [IoSliceMut::new(frame_bytes)]
            })
            .collect();

        // Call `recvmmsg` to receive multiple messages in non-blocking mode
        let msgs: Vec<RecvMsg<'_, '_, SockaddrStorage>> = match recvmmsg(
            fd,
            &mut headers,
            iovecs.iter_mut(),
            MsgFlags::MSG_DONTWAIT, // non-blocking
            None,
        ) {
            Ok(results) => results.collect(),
            Err(Errno::EAGAIN) => {
                // If no messages available, wait a bit and retry (up to 2 seconds)
                if start.elapsed().as_secs() > 2 {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(err) => panic!("recvmmsg failed: {err}"),
        };

        if msgs.is_empty() {
            // No messages received, check timeout
            if start.elapsed().as_secs() > 2 {
                break;
            }
            continue;
        }

        batch_no += 1;
        println!("batch {} received: {}", batch_no, msgs.len());

        for (i, msg) in msgs.iter().enumerate() {
            let frame = &frames[i];

            // Validate CAN ID (masking with 0x7FF for standard 11-bit ID)
            assert_eq!(frame.can_id & 0x7FF, 0x123);

            // Validate data length
            assert_eq!(frame.can_dlc, 8);

            // Validate frame payload
            let expected = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
            assert_eq!(&frame.data[..8], &expected);

            // Extract timestamp from ancillary data
            let ts = extract_timestamp_nix(msg).expect("missing timestamp");

            // Pretty print frame data in hex
            let dlc = usize::from(frame.can_dlc).min(frame.data.len());
            let data_hex = frame.data[..dlc]
                .iter()
                .map(|b| format!("{:02X}", b))
                .collect::<Vec<_>>()
                .join(" ");
            println!(
                "batch {} frame {} ts={}.{:09} can_id=0x{:03X} dlc={} data=[{}]",
                batch_no,
                i,
                ts.tv_sec(),
                ts.tv_nsec(),
                frame.can_id & 0x7FF,
                frame.can_dlc,
                data_hex
            );

            total_received += 1;
        }
    }

    println!("total_received = {}", total_received);

    // Ensure we received at least the expected number of frames
    assert!(
        total_received >= TEST_FRAMES,
        "expected {} frames, got {}",
        TEST_FRAMES,
        total_received
    );
}

/// Open a raw CAN socket on the given interface
fn open_can_socket(ifname: &str) -> i32 {
    unsafe {
        // Create raw CAN socket
        let fd = socket(AF_CAN, SOCK_RAW, CAN_RAW);
        assert!(fd >= 0, "socket failed");

        // Convert interface name to CString for FFI call
        let ifname_c = CString::new(ifname).unwrap();
        let if_index = if_nametoindex(ifname_c.as_ptr());
        assert!(
            if_index != 0,
            "if_nametoindex failed for interface {} (is it present and up?)",
            ifname
        );

        // Prepare sockaddr_can struct for binding
        let addr = sockaddr_can {
            can_family: AF_CAN as u16,
            can_ifindex: if_index as i32,
            ..mem::zeroed()
        };

        // Bind socket to interface
        let ret = bind(
            fd,
            &addr as *const _ as *const sockaddr,
            mem::size_of::<sockaddr_can>() as u32,
        );

        assert!(ret >= 0, "bind failed");

        fd
    }
}

/// Enable SO_TIMESTAMPNS on the CAN socket to receive nanosecond-resolution timestamps
fn enable_timestamp(fd: i32) {
    let enable: i32 = 1;
    unsafe {
        setsockopt(
            fd,
            SOL_SOCKET,
            SO_TIMESTAMPNS,
            &enable as *const _ as *const _,
            mem::size_of_val(&enable) as u32,
        );
    }
}

/// Extract nanosecond timestamp from the control messages of a received message
fn extract_timestamp_nix<S>(
    msg: &nix::sys::socket::RecvMsg<'_, '_, S>,
) -> Option<nix::sys::time::TimeSpec> {
    let cmsgs = msg.cmsgs().ok()?; // iterate over control messages
    for cmsg in cmsgs {
        if let ControlMessageOwned::ScmTimestampns(ts) = cmsg {
            return Some(ts); // return the first timestamp found
        }
    }
    None
}
