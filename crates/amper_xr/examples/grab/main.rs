//! Grab a ball in VR. It needs Vulkan, which Amper does not use on Apple systems.
#[cfg(not(target_vendor = "apple"))]
mod demo;

#[cfg(not(target_vendor = "apple"))]
fn main() -> amper_xr::native::Result<()> {
    demo::main()
}

#[cfg(target_vendor = "apple")]
fn main() {
    eprintln!("This example needs OpenXR on Vulkan. Amper draws with Metal on Apple systems.");
}
