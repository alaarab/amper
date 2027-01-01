//! How urgent the system takes the threads that build pipelines to be.
//!
//! Apple systems give the app's main thread far more of a busy machine than a thread nobody said
//! anything about. A renderer that builds behind a menu does so on such threads only.

/// Marks the calling thread as doing work the player waits for. The threads it starts to build
/// pipelines are marked too. Only Apple systems tell such threads apart.
pub fn player_waits() {
    #[cfg(target_vendor = "apple")]
    apple::set(apple::USER_INITIATED);
}

/// Whether the player waits for what this thread does: it is the app's main thread, or
/// [`player_waits`] was called on it.
pub fn is_waited_for() -> bool {
    #[cfg(target_vendor = "apple")]
    return apple::get() >= apple::USER_INITIATED;
    #[cfg(not(target_vendor = "apple"))]
    false
}

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod apple {
    /// `QOS_CLASS_USER_INITIATED`. The main thread's class is one above.
    pub const USER_INITIATED: u32 = 0x19;

    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
        fn qos_class_self() -> u32;
    }

    /// Gives the calling thread this class.
    pub fn set(class: u32) {
        // SAFETY: it only changes how the calling thread is scheduled.
        let refused = unsafe { pthread_set_qos_class_self_np(class, 0) };
        if refused != 0 {
            log::warn!("could not raise a pipeline thread's priority: {refused}");
        }
    }

    /// The class of the calling thread.
    pub fn get() -> u32 {
        // SAFETY: it only reads the class of the calling thread.
        unsafe { qos_class_self() }
    }
}
