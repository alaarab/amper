//! Amper's practice game with rules in Juice. See play.rs.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod play;

fn main() {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    play::main();
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    eprintln!("Juice rules need Linux on a 64-bit x86 processor for now.");
}
