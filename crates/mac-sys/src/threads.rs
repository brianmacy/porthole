//! How soon threads get a processor when the Mac is busy.

use std::io;

use libc::{pthread_set_qos_class_self_np, qos_class_t::QOS_CLASS_USER_INTERACTIVE};

/// This thread does what the user waits for right now, such as input and drawing. macOS runs it before others, and on the fast cores.
pub fn hurry() -> io::Result<()> {
    // SAFETY: it only changes the calling thread, and both values are valid.
    match unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) } {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    unsafe extern "C" {
        /// Of `pthread/qos.h`, which libc lacks.
        safe fn qos_class_self() -> u32;
    }

    #[test]
    fn a_thread_can_hurry() {
        let wanted = QOS_CLASS_USER_INTERACTIVE as u32;
        let hurried = thread::spawn(|| {
            let before = qos_class_self();
            hurry().unwrap();
            (before, qos_class_self())
        });
        let (before, after) = hurried.join().unwrap();
        assert_ne!(before, wanted);
        assert_eq!(after, wanted);
    }
}
