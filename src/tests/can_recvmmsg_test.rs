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

const BATCH: usize = 16;
const TEST_FRAMES: usize = 50;

#[test]
fn test_recvmmsg_batch_receive_multiple_frames() {
    // vcan0 is expected to be pre-configured by the environment.

    let fd = open_can_socket("vcan0");
    enable_timestamp(fd);

    // 👉 發送多筆 CAN frame（固定 ID 方便驗證）
    thread::spawn(|| {
        thread::sleep(Duration::from_millis(100));

        Command::new("cangen")
            .args([
                "vcan0",
                "-I",
                "123", // 固定 CAN ID
                "-L",
                "8", // DLC = 8
                "-D",
                "1122334455667788", // 固定 data
                "-n",
                "50", // 發送 50 筆
                "-g",
                "0", // 無延遲（高頻）
            ])
            .status()
            .expect("failed to run cangen");
    });

    let mut total_received = 0;
    let mut frames: [can_frame; BATCH] = unsafe { mem::zeroed() };
    let start = std::time::Instant::now();
    let mut batch_no: usize = 0;

    let cmsg_space = nix::cmsg_space!(nix::sys::time::TimeSpec);
    let mut headers: MultiHeaders<SockaddrStorage> =
        MultiHeaders::preallocate(BATCH, Some(cmsg_space));

    while total_received < TEST_FRAMES {
        let mut iovecs: Vec<[IoSliceMut<'_>; 1]> = frames
            .iter_mut()
            .map(|frame| {
                let frame_bytes = unsafe {
                    std::slice::from_raw_parts_mut(
                        (frame as *mut can_frame) as *mut u8,
                        mem::size_of::<can_frame>(),
                    )
                };
                [IoSliceMut::new(frame_bytes)]
            })
            .collect();

        let msgs: Vec<RecvMsg<'_, '_, SockaddrStorage>> = match recvmmsg(
            fd,
            &mut headers,
            iovecs.iter_mut(),
            MsgFlags::MSG_DONTWAIT,
            None,
        ) {
            Ok(results) => results.collect(),
            Err(Errno::EAGAIN) => {
                if start.elapsed().as_secs() > 2 {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(err) => panic!("recvmmsg failed: {err}"),
        };

        if msgs.is_empty() {
            if start.elapsed().as_secs() > 2 {
                break;
            }
            continue;
        }

        batch_no += 1;
        println!("batch {} received: {}", batch_no, msgs.len());

        for (i, msg) in msgs.iter().enumerate() {
            let frame = &frames[i];

            // ✅ 驗證 CAN ID
            assert_eq!(frame.can_id & 0x7FF, 0x123);

            // ✅ 驗證 DLC
            assert_eq!(frame.can_dlc, 8);

            // ✅ 驗證 DATA
            let expected = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
            assert_eq!(&frame.data[..8], &expected);

            let ts = extract_timestamp_nix(msg).expect("missing timestamp");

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

    // ✅ 至少收到 TEST_FRAMES
    assert!(
        total_received >= TEST_FRAMES,
        "expected {} frames, got {}",
        TEST_FRAMES,
        total_received
    );
}

fn open_can_socket(ifname: &str) -> i32 {
    unsafe {
        let fd = socket(AF_CAN, SOCK_RAW, CAN_RAW);
        assert!(fd >= 0, "socket failed");

        let ifname_c = CString::new(ifname).unwrap();
        let if_index = if_nametoindex(ifname_c.as_ptr());
        assert!(
            if_index != 0,
            "if_nametoindex failed for interface {} (is it present and up?)",
            ifname
        );

        let addr = sockaddr_can {
            can_family: AF_CAN as u16,
            can_ifindex: if_index as i32,
            ..mem::zeroed()
        };

        let ret = bind(
            fd,
            &addr as *const _ as *const sockaddr,
            mem::size_of::<sockaddr_can>() as u32,
        );

        assert!(ret >= 0, "bind failed");

        fd
    }
}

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

fn extract_timestamp_nix<S>(
    msg: &nix::sys::socket::RecvMsg<'_, '_, S>,
) -> Option<nix::sys::time::TimeSpec> {
    let cmsgs = msg.cmsgs().ok()?;
    for cmsg in cmsgs {
        if let ControlMessageOwned::ScmTimestampns(ts) = cmsg {
            return Some(ts);
        }
    }
    None
}
