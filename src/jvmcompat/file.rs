//! Reads at an offset; `std::os::wasi::fs::FileExt` is not stable.

use std::{fs::File, io, os::fd::AsRawFd};

#[repr(C)]
struct Iovec {
    data: *mut u8,
    length: usize,
}

#[link(wasm_import_module = "wasi_snapshot_preview1")]
unsafe extern "C" {
    fn fd_pread(fd: i32, buffers: *const Iovec, count: usize, offset: u64, read: *mut usize) -> i32;
}

pub fn read_exact_at(file: &File, mut offset: u64, mut output: &mut [u8]) -> io::Result<()> {
    while !output.is_empty() {
        let buffer = Iovec { data: output.as_mut_ptr(), length: output.len() };
        let mut read = 0;
        // SAFETY: one buffer, valid for `length` bytes during the call.
        let error = unsafe { fd_pread(file.as_raw_fd(), &buffer, 1, offset, &mut read) };
        if error != 0 { return Err(io::Error::from_raw_os_error(error)); }
        if read == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
        offset += read as u64;
        output = &mut output[read..];
    }
    Ok(())
}
