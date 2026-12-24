//! Plays the same enemies in Rhai and in Juice, and compares them. See compare.rs.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod compare;

fn main() {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    compare::main();
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    eprintln!("Juice rules need Linux on a 64-bit x86 processor for now.");
}
