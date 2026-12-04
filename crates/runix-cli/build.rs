//! Windows gives the main thread of a program 1 MB of stack, Linux and macOS 8 MB: the
//! commands of `runix` (many, and a server or an agent among them) need as much
//! everywhere, or a debug build overflows it on Windows before it starts.

fn main() {
    const STACK: u32 = 8 << 20;
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
            Ok("msvc") => println!("cargo:rustc-link-arg-bins=/STACK:{STACK}"),
            Ok("gnu") => println!("cargo:rustc-link-arg-bins=-Wl,--stack,{STACK}"),
            _ => {}
        }
    }
}
