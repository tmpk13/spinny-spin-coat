fn main() {
    // linkall.x pulls in the esp-hal and bootloader linker scripts.
    // It must be the last linker argument.
    println!("cargo:rustc-link-arg=-Tlinkall.x");
}
