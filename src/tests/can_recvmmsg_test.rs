// tests/can_recvmmsg_batch_test.rs

use libc::*;
use std::ffi::CString;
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

    let mut msgs: Vec<mmsghdr> = Vec::with_capacity(BATCH);
    let mut iovecs: Vec<iovec> = Vec::with_capacity(BATCH);
    let mut cbufs: Vec<[u8; 128]> = Vec::with_capacity(BATCH);

    for i in 0..BATCH {
        iovecs.push(iovec {
            iov_base: (&mut frames[i] as *mut _) as *mut _,
            iov_len: mem::size_of::<can_frame>(),
        });

        cbufs.push([0u8; 128]);

        let mut msg: mmsghdr = unsafe { mem::zeroed() };

        msg.msg_hdr.msg_iov = &mut iovecs[i];
        msg.msg_hdr.msg_iovlen = 1;

        msg.msg_hdr.msg_control = cbufs[i].as_mut_ptr() as *mut _;
        msg.msg_hdr.msg_controllen = cbufs[i].len();

        msgs.push(msg);
    }

    let start = std::time::Instant::now();
    let mut batch_no: usize = 0;

    while total_received < TEST_FRAMES {
        for msg in &mut msgs {
            msg.msg_hdr.msg_controllen = 128;
        }

        let mut timeout = timespec {
            tv_sec: 0,
            tv_nsec: 5_000_000, // 5ms
        };

        let ret = unsafe { recvmmsg(fd, msgs.as_mut_ptr(), BATCH as u32, 0, &mut timeout) };

        assert!(ret >= 0, "recvmmsg failed");

        let received = ret as usize;

        if received == 0 {
            // timeout，避免卡死
            if start.elapsed().as_secs() > 2 {
                break;
            }
            continue;
        }

        batch_no += 1;
        println!("batch received: {}", received);

        for i in 0..received {
            let frame = &frames[i];
            let dlc = usize::from(frame.can_dlc).min(frame.data.len());
            let data_hex = frame.data[..dlc]
                .iter()
                .map(|b| format!("{:02X}", b))
                .collect::<Vec<_>>()
                .join(" ");

            // ✅ 驗證 CAN ID
            assert_eq!(frame.can_id & 0x7FF, 0x123);

            // ✅ 驗證 DLC
            assert_eq!(frame.can_dlc, 8);

            // ✅ 驗證 DATA
            let expected = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
            assert_eq!(&frame.data[..8], &expected);

            // ✅ 驗證 timestamp 存在
            let ts = extract_timestamp(&msgs[i]);
            assert!(ts.is_some(), "missing timestamp");
            let ts = ts.unwrap();

            println!(
                "batch {} frame {} ts={}.{:09} can_id=0x{:03X} dlc={} data=[{}]",
                batch_no,
                i,
                ts.tv_sec,
                ts.tv_nsec,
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

fn extract_timestamp(msg: &mmsghdr) -> Option<timespec> {
    unsafe {
        let mut cmsg = CMSG_FIRSTHDR(&msg.msg_hdr as *const _ as *mut _);

        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == SOL_SOCKET && (*cmsg).cmsg_type == SO_TIMESTAMPNS {
                let data = CMSG_DATA(cmsg) as *const timespec;
                return Some(*data);
            }

            cmsg = CMSG_NXTHDR(&msg.msg_hdr as *const _ as *mut _, cmsg);
        }
    }
    None
}
