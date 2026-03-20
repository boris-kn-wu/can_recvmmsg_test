use libc::*;
use nix::sys::socket::{
    ControlMessageOwned, MsgFlags, MultiHeaders, RecvMsg, SockaddrStorage, recvmmsg,
};
use std::ffi::CString;
use std::io::IoSliceMut;
use std::mem;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const BATCH: usize = 64;
const RCVBUF_BYTES: i32 = 4 * 1024 * 1024;

fn main() {
    let running = Arc::new(AtomicBool::new(true));
    let running_for_handler = Arc::clone(&running);
    ctrlc::set_handler(move || {
        running_for_handler.store(false, Ordering::SeqCst);
    })
    .expect("failed to set Ctrl+C handler");

    let fd = open_can_socket("vcan0");
    set_receive_buffer(fd, RCVBUF_BYTES);
    enable_timestamp(fd);
    let actual_rcvbuf = get_receive_buffer(fd);
    let verbose = std::env::var("CAN_VERBOSE").ok().as_deref() == Some("1");

    let mut frames: [can_frame; BATCH] = unsafe { mem::zeroed() };
    let cmsg_space = nix::cmsg_space!(nix::sys::time::TimeSpec);
    let mut headers: MultiHeaders<SockaddrStorage> =
        MultiHeaders::preallocate(BATCH, Some(cmsg_space));
    let mut batch_no: usize = 0;
    let mut total_received: usize = 0;
    let mut last_stat = Instant::now();

    println!(
        "listening on vcan0, waiting for CAN frames... (batch={}, rcvbuf={} bytes, verbose={})",
        BATCH, actual_rcvbuf, verbose
    );

    while running.load(Ordering::SeqCst) {
        // Use poll to wait for socket readability with timeout
        let mut pollfd = pollfd {
            fd,
            events: POLLIN,
            revents: 0,
        };
        let poll_timeout = 500; // 500ms timeout for drain detection
        
        let poll_result = unsafe { poll(&mut pollfd, 1, poll_timeout) };
        match poll_result {
            n if n > 0 => {
                // Socket is readable, proceed to recvmmsg
            }
            0 => {
                // Timeout: no data available, attempt drain
                let drained = drain_pending_frames(
                    fd,
                    &mut headers,
                    &mut frames,
                    verbose,
                    &mut batch_no,
                    &mut total_received,
                );
                if drained > 0 {
                    println!(
                        "final-drain received {} frames (total={})",
                        drained, total_received
                    );
                }
                continue;
            }
            _ => panic!("poll failed"),
        }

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
            Ok(results) => {
                let result: Vec<_> = results.collect();
                result
            }
            Err(nix::errno::Errno::EAGAIN) => {
                Vec::new()
            }
            Err(err) => panic!("recvmmsg failed: {err}"),
        };

        if msgs.is_empty() {
            continue;
        }

        batch_no += 1;
        total_received += msgs.len();
        if !verbose {
            println!(
                "batch {} received: {} (total={})",
                batch_no,
                msgs.len(),
                total_received
            );
        }

        for (i, msg) in msgs.iter().enumerate() {
            let frame = &frames[i];
            let ts = extract_timestamp_nix(msg);
            let dlc = usize::from(frame.can_dlc).min(frame.data.len());
            let data_hex = frame.data[..dlc]
                .iter()
                .map(|b| format!("{:02X}", b))
                .collect::<Vec<_>>()
                .join(" ");

            if verbose {
                match ts {
                    Some(ts) => println!(
                        "batch {} frame {} ts={}.{:09} can_id=0x{:03X} dlc={} data=[{}]",
                        batch_no,
                        i,
                        ts.tv_sec(),
                        ts.tv_nsec(),
                        frame.can_id & 0x7FF,
                        frame.can_dlc,
                        data_hex
                    ),
                    None => println!(
                        "batch {} frame {} ts=missing can_id=0x{:03X} dlc={} data=[{}]",
                        batch_no,
                        i,
                        frame.can_id & 0x7FF,
                        frame.can_dlc,
                        data_hex
                    ),
                }
            }
        }

        if last_stat.elapsed() >= Duration::from_secs(1) {
            println!("stats: total_received={}", total_received);
            last_stat = Instant::now();
        }
    }

    println!("shutdown requested, closing socket");
    unsafe {
        close(fd);
    }
}

fn set_receive_buffer(fd: i32, bytes: i32) {
    unsafe {
        let ret = setsockopt(
            fd,
            SOL_SOCKET,
            SO_RCVBUF,
            &bytes as *const _ as *const _,
            mem::size_of_val(&bytes) as u32,
        );
        assert!(ret >= 0, "setsockopt SO_RCVBUF failed");
    }
}

fn get_receive_buffer(fd: i32) -> i32 {
    unsafe {
        let mut value: i32 = 0;
        let mut len = mem::size_of::<i32>() as socklen_t;
        let ret = getsockopt(
            fd,
            SOL_SOCKET,
            SO_RCVBUF,
            &mut value as *mut _ as *mut _,
            &mut len as *mut _,
        );
        assert!(ret >= 0, "getsockopt SO_RCVBUF failed");
        value
    }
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

fn drain_pending_frames(
    fd: i32,
    headers: &mut MultiHeaders<SockaddrStorage>,
    frames: &mut [can_frame; BATCH],
    verbose: bool,
    batch_no: &mut usize,
    total_received: &mut usize,
) -> usize {
    let mut drained = 0;

    loop {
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

        let msgs: Vec<RecvMsg<'_, '_, SockaddrStorage>> =
            match recvmmsg(fd, headers, iovecs.iter_mut(), MsgFlags::MSG_DONTWAIT, None) {
                Ok(results) => results.collect(),
                Err(nix::errno::Errno::EAGAIN) => break,
                Err(err) => panic!("drain recvmmsg failed: {err}"),
            };

        if msgs.is_empty() {
            break;
        }

        *batch_no += 1;
        *total_received += msgs.len();
        drained += msgs.len();

        if !verbose {
            println!(
                "batch {} received: {} (total={})",
                *batch_no,
                msgs.len(),
                *total_received
            );
        }

        for (i, msg) in msgs.iter().enumerate() {
            let frame = &frames[i];
            let ts = extract_timestamp_nix(msg);
            let dlc = usize::from(frame.can_dlc).min(frame.data.len());
            let data_hex = frame.data[..dlc]
                .iter()
                .map(|b| format!("{:02X}", b))
                .collect::<Vec<_>>()
                .join(" ");

            if verbose {
                match ts {
                    Some(ts) => println!(
                        "batch {} frame {} ts={}.{:09} can_id=0x{:03X} dlc={} data=[{}]",
                        *batch_no,
                        i,
                        ts.tv_sec(),
                        ts.tv_nsec(),
                        frame.can_id & 0x7FF,
                        frame.can_dlc,
                        data_hex
                    ),
                    None => println!(
                        "batch {} frame {} ts=missing can_id=0x{:03X} dlc={} data=[{}]",
                        *batch_no,
                        i,
                        frame.can_id & 0x7FF,
                        frame.can_dlc,
                        data_hex
                    ),
                }
            }
        }
    }

    drained
}

#[cfg(test)]
mod tests;
