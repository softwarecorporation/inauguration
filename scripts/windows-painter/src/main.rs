#![no_std]
#![no_main]

mod matrix;

#[cfg(windows)]
mod windows {
    extern "system" {
        fn ExitProcess(code: u32) -> !;
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        unsafe { ExitProcess(100) }
    }

    #[no_mangle]
    pub extern "system" fn run() -> ! {
        unsafe { ExitProcess(super::matrix::verify(false)) }
    }
}

#[cfg(target_os = "android")]
mod android {
    use core::ffi::{c_char, CStr};

    #[link(name = "c")]
    extern "C" {
        fn _exit(code: i32) -> !;
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        unsafe { _exit(100) }
    }

    // Android's precompiled core references this even with panic = "abort".
    #[no_mangle]
    pub extern "C" fn rust_eh_personality() -> ! {
        unsafe { _exit(100) }
    }

    #[no_mangle]
    pub unsafe extern "C" fn main(argc: i32, argv: *const *const c_char) -> i32 {
        let corrupt = match argc {
            1 => false,
            2 if CStr::from_ptr(*argv.add(1)) == c"--negative" => true,
            _ => return 64,
        };
        super::matrix::verify(corrupt) as i32
    }
}
