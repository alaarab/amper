//! Amper's practice game with rules in Koob. See play.rs.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod play;

fn main() {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    play::main();
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    eprintln!("Koob rules need Linux on a 64-bit x86 processor for now.");
}
