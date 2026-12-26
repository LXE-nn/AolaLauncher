//! Async-signal-safe POSIX crash guard for Android ARM64.
//!
//! Android 11–16 writes `ApplicationExitInfo` native traces as binary Tombstone protobufs,
//! so plain-text line readers get empty logs on `SIGSEGV`. Installing `sigaltstack` +
//! `sigaction(SA_SIGINFO | SA_ONSTACK | SA_RESETHAND)` lets us record the exact signal,
//! fault address, `sp`, `pc`, `lr`, and `.so` basename + hex offset into `last_engine_trace.txt`
//! using strictly async-signal-safe syscalls before letting Android terminate normally.

use std::path::Path;

#[cfg(target_os = "android")]
mod imp {
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static mut TRACE_PATH_BUF: [u8; 512] = [0; 512];
    static mut TRACE_PATH_LEN: usize = 0;

    #[repr(C, align(16))]
    struct AltStack([u8; 64 * 1024]);

    static mut MAIN_ALT_STACK: AltStack = AltStack([0; 64 * 1024]);
    static mut ENGINE_ALT_STACK: AltStack = AltStack([0; 64 * 1024]);

    struct StackWriter {
        buf: [u8; 1024],
        len: usize,
    }

    impl StackWriter {
        fn new() -> Self {
            Self { buf: [0; 1024], len: 0 }
        }

        fn push_bytes(&mut self, bytes: &[u8]) {
            let avail = self.buf.len().saturating_sub(self.len);
            let n = bytes.len().min(avail);
            self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
            self.len += n;
        }

        fn push_str(&mut self, s: &str) {
            self.push_bytes(s.as_bytes());
        }

        fn push_i64(&mut self, mut v: i64) {
            if v < 0 {
                self.push_str("-");
                v = v.wrapping_neg();
            }
            self.push_u64(v as u64);
        }

        fn push_u64(&mut self, mut v: u64) {
            let mut tmp = [0u8; 24];
            let mut i = 0usize;
            if v == 0 {
                self.push_str("0");
                return;
            }
            while v > 0 && i < tmp.len() {
                tmp[i] = b'0' + (v % 10) as u8;
                v /= 10;
                i += 1;
            }
            while i > 0 {
                i -= 1;
                self.push_bytes(&[tmp[i]]);
            }
        }

        fn push_hex(&mut self, v: u64) {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            self.push_str("0x");
            if v == 0 {
                self.push_str("0");
                return;
            }
            let mut tmp = [0u8; 16];
            let mut n = 0usize;
            let mut x = v;
            while x > 0 && n < 16 {
                tmp[n] = HEX[(x & 0xf) as usize];
                x >>= 4;
                n += 1;
            }
            while n > 0 {
                n -= 1;
                self.push_bytes(&[tmp[n]]);
            }
        }

        unsafe fn push_cstr_basename(&mut self, ptr: *const libc::c_char) {
            if ptr.is_null() {
                self.push_str("?");
                return;
            }
            let mut total = 0usize;
            let mut last_slash: Option<usize> = None;
            while total < 256 {
                let ch = unsafe { *ptr.add(total) } as u8;
                if ch == 0 {
                    break;
                }
                if ch == b'/' {
                    last_slash = Some(total);
                }
                total += 1;
            }
            let start = last_slash.map(|i| i + 1).unwrap_or(0);
            let slice = unsafe { std::slice::from_raw_parts(ptr.add(start) as *const u8, total - start) };
            self.push_bytes(slice);
        }

        unsafe fn push_addr_symbol(&mut self, label: &str, addr: u64) {
            self.push_str(label);
            self.push_hex(addr);
            if addr == 0 {
                return;
            }
            let mut dl: libc::Dl_info = unsafe { std::mem::zeroed() };
            let ok = unsafe { libc::dladdr(addr as *const c_void, &mut dl) };
            if ok != 0 && !dl.dli_fname.is_null() {
                self.push_str("(");
                unsafe { self.push_cstr_basename(dl.dli_fname) };
                let base = dl.dli_fbase as u64;
                if addr >= base {
                    self.push_str("+");
                    self.push_hex(addr - base);
                }
                self.push_str(")");
            }
        }
    }

    extern "C" fn crash_signal_handler(
        sig: libc::c_int,
        info: *mut libc::siginfo_t,
        uctx: *mut c_void,
    ) {
        let mut w = StackWriter::new();
        w.push_str("NATIVE_SIG=");
        w.push_i64(sig as i64);
        if !info.is_null() {
            let si = unsafe { &*info };
            w.push_str(" code=");
            w.push_i64(si.si_code as i64);
        }

        #[cfg(target_arch = "aarch64")]
        if !uctx.is_null() {
            let uc = unsafe { &*(uctx as *const libc::ucontext_t) };
            let mc = &uc.uc_mcontext;
            w.push_str(" fault=");
            w.push_hex(mc.fault_address);
            w.push_str(" sp=");
            w.push_hex(mc.sp);
            unsafe {
                w.push_addr_symbol(" pc=", mc.pc);
                w.push_addr_symbol(" lr=", mc.regs[30]);
            }
            // Walk up to 4 aarch64 frame-pointer entries safely within a bounded stack window.
            let mut fp = mc.regs[29];
            let sp = mc.sp;
            if fp >= sp && fp.wrapping_sub(sp) < 16 * 1024 * 1024 && (fp & 0xf) == 0 {
                w.push_str(" bt=[");
                for step in 0..4 {
                    let next_fp = unsafe { *(fp as *const u64) };
                    let ret_lr = unsafe { *((fp + 8) as *const u64) };
                    if ret_lr == 0 {
                        break;
                    }
                    if step > 0 {
                        w.push_str(",");
                    }
                    unsafe { w.push_addr_symbol("", ret_lr) };
                    if next_fp <= fp || next_fp.wrapping_sub(fp) > 2 * 1024 * 1024 || (next_fp & 0xf) != 0 {
                        break;
                    }
                    fp = next_fp;
                }
                w.push_str("]");
            }
        }
        w.push_str("\n");

        unsafe {
            if TRACE_PATH_LEN > 0 {
                let fd = libc::open(
                    std::ptr::addr_of!(TRACE_PATH_BUF) as *const libc::c_char,
                    libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
                    0o644,
                );
                if fd >= 0 {
                    let _ = libc::write(fd, w.buf.as_ptr() as *const c_void, w.len);
                    let _ = libc::close(fd);
                }
            }
            libc::raise(sig);
        }
    }

    pub fn install(trace_path: &Path) {
        if INSTALLED.swap(true, Ordering::AcqRel) {
            return;
        }
        let s = trace_path.to_string_lossy();
        let bytes = s.as_bytes();
        let copy_len = bytes.len().min(511);
        unsafe {
            let dst = std::ptr::addr_of_mut!(TRACE_PATH_BUF) as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, copy_len);
            *dst.add(copy_len) = 0;
            TRACE_PATH_LEN = copy_len;

            let ss = libc::stack_t {
                ss_sp: std::ptr::addr_of_mut!(MAIN_ALT_STACK.0) as *mut c_void,
                ss_flags: 0,
                ss_size: std::mem::size_of::<AltStack>(),
            };
            let _ = libc::sigaltstack(&ss, std::ptr::null_mut());

            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = crash_signal_handler as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESETHAND;
            libc::sigemptyset(&mut sa.sa_mask);

            for &sig in &[libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT, libc::SIGILL] {
                let _ = libc::sigaction(sig, &sa, std::ptr::null_mut());
            }
        }
    }

    pub fn install_engine_thread_altstack() {
        unsafe {
            let ss = libc::stack_t {
                ss_sp: std::ptr::addr_of_mut!(ENGINE_ALT_STACK.0) as *mut c_void,
                ss_flags: 0,
                ss_size: std::mem::size_of::<AltStack>(),
            };
            let _ = libc::sigaltstack(&ss, std::ptr::null_mut());
        }
    }
}

pub fn install(trace_path: &Path) {
    #[cfg(target_os = "android")]
    imp::install(trace_path);
    #[cfg(not(target_os = "android"))]
    let _ = trace_path;
}

pub fn install_engine_thread_altstack() {
    #[cfg(target_os = "android")]
    imp::install_engine_thread_altstack();
}
