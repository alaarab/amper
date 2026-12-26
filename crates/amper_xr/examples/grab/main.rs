//! Grab a ball in VR. It needs Vulkan, so on Apple systems it only says so.
#[cfg(not(target_vendor = "apple"))]
mod demo;

#[cfg(not(target_vendor = "apple"))]
fn main() -> amper_xr::native::Result<()> {
    demo::main()
}

#[cfg(target_vendor = "apple")]
fn main() {
    eprintln!("This example needs OpenXR on Vulkan, which Apple systems do not have.");
}
