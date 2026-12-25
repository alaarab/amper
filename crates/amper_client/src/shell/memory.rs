//! How a page asks the browser for memory.
//!
//! On its own the allocator grows a page by what the request at hand needs, often 64 KiB, and
//! each step takes a good part of a millisecond. So the shell asks for larger pieces ahead of
//! time. A page's memory never shrinks, so it asks for little more than the page will use.

/// Target for all the memory a page holds before the game loads. Many games load within it.
pub(crate) const LOADING: usize = 256 << 20;

/// Target for all the memory a page holds before the scene renderer is built. A page with enough
/// free memory stays below it.
pub(crate) const SCENE: usize = 320 << 20;

/// The piece the shell asks for once a page holds more than those targets: 256 of the smallest
/// steps in one, and little to leave unused. Between two looks the allocator can still take small
/// steps, when a frame needs more than the free piece.
const PIECE: usize = 16 << 20;

/// A page's memory, as far as the shell can see it.
pub(crate) trait Page {
    /// Everything the page holds, used or free. How much of it is free cannot be seen.
    fn held(&self) -> usize;

    /// Makes one free piece of `bytes`. The page grows only when it has none that large.
    /// False when the browser refuses.
    fn make_free(&mut self, bytes: usize) -> bool;
}

/// Grows a page ahead of the allocator.
pub(crate) struct Reservation {
    /// What the page held after the last look.
    seen: usize,
    /// The browser refused even one [`PIECE`]. From then on the allocator takes what it gets.
    refused: bool,
}

impl Reservation {
    pub(crate) const fn new() -> Self {
        Self {
            seen: 0,
            refused: false,
        }
    }

    /// Grows `page` to about `total` in one step, by no more than it lacks. A page that lacks
    /// less than one [`PIECE`], or holds more than `total`, gets one free piece instead.
    ///
    /// A phone that refuses the whole step is asked for one piece, and [`follow`](Self::follow)
    /// asks for the others as the page needs them.
    pub(crate) fn reserve(&mut self, page: &mut impl Page, total: usize) {
        if !self.refused {
            let bytes = missing(page.held(), total);
            self.refused = !page.make_free(bytes) && (bytes == PIECE || !page.make_free(PIECE));
        }
        self.seen = page.held();
    }

    /// Asks for a free piece when the page grew since the last look, because then its free memory
    /// has run out. Call it once a frame. Growth within the frame is not seen until then.
    pub(crate) fn follow(&mut self, page: &mut impl Page) {
        if page.held() > self.seen {
            self.reserve(page, 0);
        }
    }
}

/// How much to ask for when a page holds `held` and should hold `total`.
fn missing(held: usize, total: usize) -> usize {
    total.saturating_sub(held).max(PIECE)
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use std::cell::RefCell;

    use super::{Page, Reservation};

    struct Memory;

    impl Page for Memory {
        fn held(&self) -> usize {
            // Counted in 64 KiB pages. All 4 GiB would not fit a `usize`.
            core::arch::wasm32::memory_size::<0>().saturating_mul(64 << 10)
        }

        fn make_free(&mut self, bytes: usize) -> bool {
            // Growing the memory directly would hide the new part from the allocator.
            let mut room = Vec::<u8>::new();
            let made = room.try_reserve_exact(bytes).is_ok();
            if !made {
                log::warn!("the browser did not reserve {} MiB at once", bytes >> 20);
            }
            drop(std::hint::black_box(room));
            made
        }
    }

    thread_local! {
        static RESERVATION: RefCell<Reservation> = const { RefCell::new(Reservation::new()) };
    }

    /// See [`Reservation::reserve`].
    pub(crate) fn reserve(total: usize) {
        RESERVATION.with_borrow_mut(|reservation| reservation.reserve(&mut Memory, total));
    }

    /// See [`Reservation::follow`].
    pub(crate) fn follow() {
        RESERVATION.with_borrow_mut(|reservation| reservation.follow(&mut Memory));
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{follow, reserve};

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;
    const STEP: usize = 64 << 10;

    /// A page whose free memory is one piece at the end, as after a fresh start.
    struct TestPage {
        held: usize,
        free: usize,
        limit: usize,
        steps: usize,
        refusals: usize,
    }

    impl TestPage {
        fn new(held: usize, free: usize) -> Self {
            Self {
                held,
                free,
                limit: usize::MAX,
                steps: 0,
                refusals: 0,
            }
        }

        /// Takes `bytes`. A request that does not fit grows the page by its whole size.
        fn take(&mut self, bytes: usize) -> bool {
            if self.free < bytes {
                let grow = bytes.next_multiple_of(STEP);
                if self.held + grow > self.limit {
                    self.refusals += 1;
                    return false;
                }
                self.held += grow;
                self.free += grow;
                self.steps += 1;
            }
            self.free -= bytes;
            true
        }

        /// Loads `bytes` in small requests, 1 MiB a frame.
        fn load(&mut self, bytes: usize, mut frame: impl FnMut(&mut Self)) {
            for _ in 0..bytes / MIB {
                for _ in 0..MIB / STEP {
                    assert!(self.take(STEP), "the page is out of memory");
                }
                frame(self);
            }
        }
    }

    impl Page for TestPage {
        fn held(&self) -> usize {
            self.held
        }

        fn make_free(&mut self, bytes: usize) -> bool {
            let made = self.take(bytes);
            if made {
                self.free += bytes;
            }
            made
        }
    }

    #[test]
    fn a_page_grows_to_the_total_and_not_by_it() {
        for held in [12 * MIB, 230 * MIB] {
            let mut page = TestPage::new(held, 0);
            Reservation::new().reserve(&mut page, LOADING);
            assert_eq!((page.held, page.steps), (256 * MIB, 1), "from {held} bytes");
        }
    }

    #[test]
    fn a_page_near_or_past_the_total_gets_one_piece() {
        for held in [250 * MIB, 256 * MIB, 400 * MIB] {
            let mut page = TestPage::new(held, 0);
            Reservation::new().reserve(&mut page, LOADING);
            assert_eq!((page.held, page.steps), (held + PIECE, 1));
        }
    }

    #[test]
    fn free_memory_inside_the_page_is_used_first() {
        let mut page = TestPage::new(LOADING, 100 * MIB);
        Reservation::new().reserve(&mut page, SCENE);
        assert_eq!((page.held, page.steps), (LOADING, 0));
    }

    #[test]
    fn a_page_past_the_total_still_grows_in_few_steps() {
        let mut alone = TestPage::new(400 * MIB, 0);
        alone.load(170 * MIB, |_| {});
        assert_eq!(alone.steps, 2720, "one for every 64 KiB");

        let mut page = TestPage::new(400 * MIB, 0);
        let mut reservation = Reservation::new();
        reservation.reserve(&mut page, LOADING);
        page.load(170 * MIB, |page| reservation.follow(page));
        assert!(page.steps <= alone.steps / 10, "{} steps", page.steps);
        assert!(page.held < (400 + 170) * MIB + 2 * PIECE, "{}", page.held);

        // A page that no longer grows is left alone.
        let (held, steps) = (page.held, page.steps);
        for _ in 0..1000 {
            reservation.follow(&mut page);
        }
        assert_eq!((page.held, page.steps), (held, steps));
    }

    #[test]
    fn a_phone_that_refuses_the_whole_step_gets_pieces_until_it_refuses_those() {
        let mut page = TestPage {
            limit: 100 * MIB,
            ..TestPage::new(20 * MIB, 0)
        };
        let mut reservation = Reservation::new();
        reservation.reserve(&mut page, LOADING);
        assert_eq!((page.held, page.refusals), (20 * MIB + PIECE, 1));

        // It can use everything the phone gives, and is refused one piece, not one a frame.
        page.load(80 * MIB, |page| reservation.follow(page));
        assert_eq!((page.held, page.free), (100 * MIB, 0));
        assert_eq!(page.refusals, 2);
        reservation.reserve(&mut page, SCENE);
        assert_eq!(page.refusals, 2);
    }
}
