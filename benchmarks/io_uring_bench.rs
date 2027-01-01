// benchmarks/io_uring_bench.rs
// Zero-dependency Rust parity target for `benchmarks/io_uring_bench.ichor`.
//
// Prints the exact same 6 deterministic integer metrics (one per line):
//   1. active_uring_supported (1 or 0)
//   2. uring_file_io_ns       (elapsed ns for 4 MiB batched file I/O on io_uring, or 0)
//   3. poll_file_io_ns        (elapsed ns for 4 MiB batched file I/O on pread/pwrite fallback)
//   4. socket_pingpong_ns     (elapsed ns for 256 4 KiB socketpair round-trips)
//   5. splice_4mb_ns          (elapsed ns for 4 MiB kernel-space splice file-to-file copy)
//   6. mmap_scan_4mb_ns       (elapsed ns for 4 MiB zero-copy mmap FNV-1a checksum scan)

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

const AF_UNIX: i32 = 1;
const SOCK_STREAM: i32 = 1;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 0x01;
const MAP_POPULATE: i32 = 0x08000;
const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

const O_RDWR: i32 = 2;
const O_CREAT: i32 = 64;
const O_TRUNC: i32 = 512;

#[cfg(target_os = "linux")]
const SYS_IO_URING_SETUP: i64 = 425;
#[cfg(target_os = "linux")]
const SYS_IO_URING_ENTER: i64 = 426;

const IORING_OFF_SQ_RING: i64 = 0;
const IORING_OFF_CQ_RING: i64 = 0x8000000;
const IORING_OFF_SQES: i64 = 0x10000000;
const IORING_ENTER_GETEVENTS: u32 = 1;
const IORING_OP_READ: u8 = 22;
const IORING_OP_WRITE: u8 = 23;

#[repr(C)]
#[derive(Default)]
struct IoSqringOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    flags: u32,
    dropped: u32,
    array: u32,
    resv1: u32,
    user_addr: u64,
}

#[repr(C)]
#[derive(Default)]
struct IoCqringOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    overflow: u32,
    cqes: u32,
    flags: u32,
    resv1: u32,
    user_addr: u64,
}

#[repr(C)]
#[derive(Default)]
struct IoUringParams {
    sq_entries: u32,
    cq_entries: u32,
    flags: u32,
    sq_thread_cpu: u32,
    sq_thread_idle: u32,
    features: u32,
    wq_fd: u32,
    resv: [u32; 3],
    sq_off: IoSqringOffsets,
    cq_off: IoCqringOffsets,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoUringSqe {
    opcode: u8,
    flags: u8,
    ioprio: u16,
    fd: i32,
    off: u64,
    addr: u64,
    len: u32,
    rw_flags: u32,
    user_data: u64,
    buf_index: u16,
    personality: u16,
    splice_fd_in: i32,
    pad2: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoUringCqe {
    user_data: u64,
    res: i32,
    flags: u32,
}

// SAFETY: Standard POSIX/Linux libc and syscall FFI declarations for zero-dependency I/O benchmark parity.
extern "C" {
    fn open(pathname: *const i8, flags: i32, ...) -> i32;
    fn unlink(pathname: *const i8) -> i32;
    fn close(fd: i32) -> i32;
    fn pwrite(fd: i32, buf: *const c_void, count: usize, offset: i64) -> isize;
    fn pread(fd: i32, buf: *mut c_void, count: usize, offset: i64) -> isize;
    fn socketpair(domain: i32, ty: i32, protocol: i32, sv: *mut i32) -> i32;
    fn send(sockfd: i32, buf: *const c_void, len: usize, flags: i32) -> isize;
    fn recv(sockfd: i32, buf: *mut c_void, len: usize, flags: i32) -> isize;
    fn pipe(pipefd: *mut i32) -> i32;
    fn mmap(addr: *mut c_void, length: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> i32;
    fn getpid() -> i32;
    #[cfg(target_os = "linux")]
    fn splice(
        fd_in: i32,
        off_in: *mut i64,
        fd_out: i32,
        off_out: *mut i64,
        len: usize,
        flags: u32,
    ) -> isize;
    #[cfg(target_os = "linux")]
    fn syscall(num: i64, ...) -> i64;
}

fn open_temp_file(tag: u32) -> i32 {
    // SAFETY: `path` is NUL-terminated and lives across `open` and `unlink`; `getpid` has no preconditions.
    unsafe {
        let pid = getpid();
        let path = format!("/tmp/ichor_rs_uring_bench_{}_{}\0", pid, tag);
        let fd = open(path.as_ptr() as *const i8, O_RDWR | O_CREAT | O_TRUNC, 0o600u32);
        if fd >= 0 {
            unlink(path.as_ptr() as *const i8);
        }
        fd
    }
}

#[cfg(target_os = "linux")]
fn bench_uring_file_io(total_bytes: usize, block_size: usize) -> Option<i64> {
    if std::env::var("ICHOR_DISABLE_IO_URING").ok().as_deref() == Some("1") {
        return None;
    }
    // SAFETY: Linux io_uring setup/enter syscalls, ring mmaps, and ring buffer pointer arithmetic are bounds-checked against kernel-populated `IoUringParams` offsets and cleaned up on every exit path.
    unsafe {
        let mut params = IoUringParams::default();
        let ring_fd = syscall(SYS_IO_URING_SETUP, 128u32, &mut params as *mut IoUringParams) as i32;
        if ring_fd < 0 {
            return None;
        }

        let sq_ring_sz = params.sq_off.array as usize + params.sq_entries as usize * 4;
        let cq_ring_sz = params.cq_off.cqes as usize
            + params.cq_entries as usize * std::mem::size_of::<IoUringCqe>();
        let sqes_sz = params.sq_entries as usize * std::mem::size_of::<IoUringSqe>();

        let sq_ptr = mmap(
            ptr::null_mut(),
            sq_ring_sz,
            PROT_READ | PROT_WRITE,
            MAP_SHARED | MAP_POPULATE,
            ring_fd,
            IORING_OFF_SQ_RING,
        );
        let cq_ptr = mmap(
            ptr::null_mut(),
            cq_ring_sz,
            PROT_READ | PROT_WRITE,
            MAP_SHARED | MAP_POPULATE,
            ring_fd,
            IORING_OFF_CQ_RING,
        );
        let sqes_ptr = mmap(
            ptr::null_mut(),
            sqes_sz,
            PROT_READ | PROT_WRITE,
            MAP_SHARED | MAP_POPULATE,
            ring_fd,
            IORING_OFF_SQES,
        );
        if sq_ptr == MAP_FAILED || cq_ptr == MAP_FAILED || sqes_ptr == MAP_FAILED {
            if sq_ptr != MAP_FAILED { munmap(sq_ptr, sq_ring_sz); }
            if cq_ptr != MAP_FAILED { munmap(cq_ptr, cq_ring_sz); }
            if sqes_ptr != MAP_FAILED { munmap(sqes_ptr, sqes_sz); }
            close(ring_fd);
            return None;
        }

        let fd = open_temp_file(1);
        if fd < 0 {
            munmap(sq_ptr, sq_ring_sz);
            munmap(cq_ptr, cq_ring_sz);
            munmap(sqes_ptr, sqes_sz);
            close(ring_fd);
            return None;
        }

        let mut wbuf = vec![0u8; block_size];
        let mut rbuf = vec![0u8; block_size];
        for (i, b) in wbuf.iter_mut().enumerate() {
            *b = ((i * 7 + 1) & 255) as u8;
        }

        let sq_tail = &*(sq_ptr.add(params.sq_off.tail as usize) as *const AtomicU32);
        let sq_mask = *(sq_ptr.add(params.sq_off.ring_mask as usize) as *const u32);
        let sq_array = sq_ptr.add(params.sq_off.array as usize) as *mut u32;
        let cq_head = &*(cq_ptr.add(params.cq_off.head as usize) as *const AtomicU32);
        let cq_tail = &*(cq_ptr.add(params.cq_off.tail as usize) as *const AtomicU32);
        let sqes = sqes_ptr as *mut IoUringSqe;

        let blocks = total_bytes / block_size;
        let batch = 64usize;
        let t0 = Instant::now();

        for pass in 0..2 {
            let mut b = 0usize;
            while b < blocks {
                let n = (blocks - b).min(batch);
                let mut tail = sq_tail.load(Ordering::Relaxed);
                for k in 0..n {
                    let idx = (tail & sq_mask) as usize;
                    let sqe = &mut *sqes.add(idx);
                    *sqe = IoUringSqe::default();
                    sqe.opcode = if pass == 0 { IORING_OP_WRITE } else { IORING_OP_READ };
                    sqe.fd = fd;
                    sqe.off = ((b + k) * block_size) as u64;
                    sqe.addr = if pass == 0 {
                        wbuf.as_ptr() as u64
                    } else {
                        rbuf.as_mut_ptr() as u64
                    };
                    sqe.len = block_size as u32;
                    sqe.user_data = (b + k) as u64;
                    *sq_array.add(idx) = idx as u32;
                    tail = tail.wrapping_add(1);
                }
                sq_tail.store(tail, Ordering::Release);
                let ret = syscall(
                    SYS_IO_URING_ENTER,
                    ring_fd,
                    n as u32,
                    n as u32,
                    IORING_ENTER_GETEVENTS,
                    ptr::null::<c_void>(),
                    0usize,
                );
                if ret < 0 {
                    close(fd);
                    munmap(sq_ptr, sq_ring_sz);
                    munmap(cq_ptr, cq_ring_sz);
                    munmap(sqes_ptr, sqes_sz);
                    close(ring_fd);
                    return None;
                }
                let mut reaped = 0usize;
                while reaped < n {
                    let c_head = cq_head.load(Ordering::Relaxed);
                    let c_tail = cq_tail.load(Ordering::Acquire);
                    let avail = c_tail.wrapping_sub(c_head) as usize;
                    if avail > 0 {
                        let take = avail.min(n - reaped);
                        cq_head.store(c_head.wrapping_add(take as u32), Ordering::Release);
                        reaped += take;
                    } else {
                        syscall(
                            SYS_IO_URING_ENTER,
                            ring_fd,
                            0u32,
                            (n - reaped) as u32,
                            IORING_ENTER_GETEVENTS,
                            ptr::null::<c_void>(),
                            0usize,
                        );
                    }
                }
                b += n;
            }
        }

        let elapsed = t0.elapsed().as_nanos() as i64;
        close(fd);
        munmap(sq_ptr, sq_ring_sz);
        munmap(cq_ptr, cq_ring_sz);
        munmap(sqes_ptr, sqes_sz);
        close(ring_fd);
        Some(elapsed)
    }
}

#[cfg(not(target_os = "linux"))]
fn bench_uring_file_io(_total_bytes: usize, _block_size: usize) -> Option<i64> {
    None
}

fn bench_poll_file_io(total_bytes: usize, block_size: usize) -> i64 {
    // SAFETY: `fd` is checked non-negative, `wbuf`/`rbuf` are valid for `block_size` bytes across `pwrite`/`pread`, and `fd` is closed before returning.
    unsafe {
        let fd = open_temp_file(2);
        if fd < 0 {
            return -1;
        }
        let mut wbuf = vec![0u8; block_size];
        let mut rbuf = vec![0u8; block_size];
        for (i, b) in wbuf.iter_mut().enumerate() {
            *b = ((i * 7 + 1) & 255) as u8;
        }
        let blocks = total_bytes / block_size;
        let t0 = Instant::now();
        for b in 0..blocks {
            let off = (b * block_size) as i64;
            if pwrite(fd, wbuf.as_ptr() as *const c_void, block_size, off) != block_size as isize {
                close(fd);
                return -2;
            }
        }
        for b in 0..blocks {
            let off = (b * block_size) as i64;
            if pread(fd, rbuf.as_mut_ptr() as *mut c_void, block_size, off) != block_size as isize {
                close(fd);
                return -3;
            }
        }
        let elapsed = t0.elapsed().as_nanos() as i64;
        close(fd);
        elapsed
    }
}

fn bench_socket_pingpong(iters: usize, msg_size: usize) -> i64 {
    // SAFETY: `sv` is a valid 2-element array for `socketpair`, `send`/`recv` stay within `wbuf`/`rbuf` bounds (`sent`/`got < msg_size`), and both descriptors are closed before returning.
    unsafe {
        let mut sv = [0i32; 2];
        if socketpair(AF_UNIX, SOCK_STREAM, 0, sv.as_mut_ptr()) != 0 {
            return -1;
        }
        let wbuf: Vec<u8> = (0..msg_size).map(|i| (i & 255) as u8).collect();
        let mut rbuf = vec![0u8; msg_size];
        let t0 = Instant::now();
        for _ in 0..iters {
            let mut sent = 0usize;
            while sent < msg_size {
                let n = send(sv[0], wbuf.as_ptr().add(sent) as *const c_void, msg_size - sent, 0);
                if n <= 0 {
                    close(sv[0]);
                    close(sv[1]);
                    return -2;
                }
                sent += n as usize;
            }
            let mut got = 0usize;
            while got < msg_size {
                let n = recv(sv[1], rbuf.as_mut_ptr().add(got) as *mut c_void, msg_size - got, 0);
                if n <= 0 {
                    close(sv[0]);
                    close(sv[1]);
                    return -3;
                }
                got += n as usize;
            }
        }
        let elapsed = t0.elapsed().as_nanos() as i64;
        close(sv[0]);
        close(sv[1]);
        elapsed
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn bench_splice_and_mmap(total_bytes: usize) -> Result<(i64, i64), i32> {
    // SAFETY: File descriptors, pipes, `splice` offsets, and the `mmap` mapping of length `total_bytes` are validated before constructing the read-only slice and released on every exit path.
    unsafe {
        let src_fd = open_temp_file(3);
        let dst_fd = open_temp_file(4);
        if src_fd < 0 || dst_fd < 0 {
            if src_fd >= 0 { close(src_fd); }
            if dst_fd >= 0 { close(dst_fd); }
            return Err(-1);
        }
        let chunk = 65536usize;
        let cbuf: Vec<u8> = (0..chunk).map(|i| ((i * 13) & 255) as u8).collect();
        let mut off = 0usize;
        while off < total_bytes {
            if pwrite(src_fd, cbuf.as_ptr() as *const c_void, chunk, off as i64) != chunk as isize {
                close(src_fd);
                close(dst_fd);
                return Err(-2);
            }
            off += chunk;
        }

        let t0 = Instant::now();
        #[cfg(target_os = "linux")]
        {
            let mut pfd = [0i32; 2];
            if pipe(pfd.as_mut_ptr()) != 0 {
                close(src_fd);
                close(dst_fd);
                return Err(-3);
            }
            let mut in_off: i64 = 0;
            let mut out_off: i64 = 0;
            let mut rem = total_bytes;
            while rem > 0 {
                let step = rem.min(65536);
                let n1 = splice(src_fd, &mut in_off, pfd[1], ptr::null_mut(), step, 0);
                if n1 <= 0 {
                    close(pfd[0]);
                    close(pfd[1]);
                    close(src_fd);
                    close(dst_fd);
                    return Err(-4);
                }
                let mut to_write = n1 as usize;
                while to_write > 0 {
                    let n2 = splice(pfd[0], ptr::null_mut(), dst_fd, &mut out_off, to_write, 0);
                    if n2 <= 0 {
                        close(pfd[0]);
                        close(pfd[1]);
                        close(src_fd);
                        close(dst_fd);
                        return Err(-5);
                    }
                    to_write -= n2 as usize;
                }
                rem -= n1 as usize;
            }
            close(pfd[0]);
            close(pfd[1]);
        }
        let splice_ns = t0.elapsed().as_nanos() as i64;

        let t1 = Instant::now();
        let mptr = mmap(ptr::null_mut(), total_bytes, PROT_READ, MAP_SHARED, dst_fd, 0);
        if mptr == MAP_FAILED {
            close(src_fd);
            close(dst_fd);
            return Err(-6);
        }
        let slice = std::slice::from_raw_parts(mptr as *const u8, total_bytes);
        let checksum = fnv1a_64(slice);
        munmap(mptr, total_bytes);
        let mmap_ns = t1.elapsed().as_nanos() as i64;
        close(src_fd);
        close(dst_fd);
        if checksum == 0 {
            return Err(-7);
        }
        Ok((splice_ns, mmap_ns))
    }
}

fn main() {
    let total_bytes = 4 * 1024 * 1024;
    let block_size = 16384;

    match bench_uring_file_io(total_bytes, block_size) {
        Some(u_ns) => {
            println!("1");
            println!("{}", u_ns);
        }
        None => {
            println!("0");
            println!("0");
        }
    }

    let p_ns = bench_poll_file_io(total_bytes, block_size);
    if p_ns < 0 {
        std::process::exit(2);
    }
    println!("{}", p_ns);

    let s_ns = bench_socket_pingpong(256, 4096);
    if s_ns < 0 {
        std::process::exit(3);
    }
    println!("{}", s_ns);

    match bench_splice_and_mmap(total_bytes) {
        Ok((splice_ns, mmap_ns)) => {
            println!("{}", splice_ns);
            println!("{}", mmap_ns);
        }
        Err(_) => std::process::exit(4),
    }
}
