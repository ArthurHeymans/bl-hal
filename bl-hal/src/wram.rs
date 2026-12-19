//! Statics in WRAM via [`crate::wram_bss!`].
//!
//! The `memory-x` and `rt` layout zeroes `.wram_bss` at reset instead of loading initializers, so
//! an initializer written on a static placed there is silently dropped. [`WramCell`] is valid as
//! all-zero bytes for every `T`. Its value is either the zeroed memory itself
//! ([`WramCell::take_zeroed`], for `T: bytemuck::Zeroable`) or set at runtime with
//! [`WramCell::init`].

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};

/// A once-initialized `T` in `.wram_bss`. Declare it with [`crate::wram_bss!`].
pub struct WramCell<T> {
    taken: AtomicBool,
    value: UnsafeCell<MaybeUninit<T>>,
}

// SAFETY: `taken` hands out the `&mut T` at most once.
unsafe impl<T: Send> Sync for WramCell<T> {}

impl<T> WramCell<T> {
    /// Zero-initialized cell. Use [`crate::wram_bss!`], which places it in `.wram_bss` on
    /// `riscv32`.
    #[doc(hidden)]
    pub const fn new() -> Self {
        Self {
            taken: AtomicBool::new(false),
            value: UnsafeCell::new(MaybeUninit::zeroed()),
        }
    }

    /// Store `value` and return a `'static` reference to it. The compiler usually builds
    /// `value` in place, so large values need not fit on the stack.
    ///
    /// # Panics
    /// If called more than once.
    pub fn init(&'static self, value: T) -> &'static mut T {
        self.uninit().write(value)
    }

    /// Like [`Self::init`], building the value with `f`.
    pub fn init_with(&'static self, f: impl FnOnce() -> T) -> &'static mut T {
        self.uninit().write(f())
    }

    /// The zeroed value the layout left at reset, without copying anything. Use this for large
    /// buffers: [`Self::init`] may build its argument on the stack in debug builds.
    ///
    /// # Panics
    /// If the cell was already taken or initialized.
    #[allow(clippy::mut_from_ref)] // unique: see `uninit`
    pub fn take_zeroed(&'static self) -> &'static mut T
    where
        T: bytemuck::Zeroable,
    {
        // SAFETY: `.wram_bss` is zeroed at reset (enforced by `__wram_bss_zeroed` in `uninit`),
        // nothing wrote the value since because `taken` was false, and all-zero is a valid `T`.
        unsafe { self.uninit().assume_init_mut() }
    }

    // `taken` makes the returned `&mut` unique, like `static_cell::StaticCell`.
    #[allow(clippy::mut_from_ref)]
    fn uninit(&'static self) -> &'static mut MaybeUninit<T> {
        #[cfg(target_arch = "riscv32")]
        {
            unsafe extern "C" {
                // Defined only by layouts that place `.wram_bss` and zero it at reset (bl-hal's
                // `memory-x` + `rt` layout). Without it, `taken` could hold stale data.
                static __wram_bss_zeroed: u8;
            }
            core::hint::black_box(&raw const __wram_bss_zeroed);
        }
        if self.taken.swap(true, Ordering::AcqRel) {
            panic!("WramCell already initialized");
        }
        // SAFETY: `taken` was false, so this is the only reference.
        unsafe { &mut *self.value.get() }
    }
}

/// Declare a `static` [`WramCell`] in WRAM (`.wram_bss`, `memory-x` + `rt` layout).
///
/// ```ignore
/// bl_hal::wram_bss! {
///     static RX_BUF: [u8; 32 * 1024];
///     static WINDOW: RxStorage;
/// }
/// let rx_buf: &'static mut [u8; 32 * 1024] = RX_BUF.take_zeroed();
/// let window: &'static mut RxStorage = WINDOW.init(RxStorage::new());
/// ```
///
/// The layout must place `.wram_bss`, zero it at reset and define `__wram_bss_zeroed`;
/// `memory-x` with `rt` does. Otherwise using a cell fails to link on `riscv32`.
#[macro_export]
macro_rules! wram_bss {
    ($($(#[$m:meta])* $vis:vis static $name:ident: $ty:ty;)+) => {
        $(
            $(#[$m])*
            // SAFETY: on `riscv32`, `uninit()` references `__wram_bss_zeroed` so linking fails
            // unless the layout zeroes `.wram_bss` at reset, matching `MaybeUninit::zeroed()`.
            #[cfg_attr(target_arch = "riscv32", unsafe(link_section = ".wram_bss"))]
            $vis static $name: $crate::wram::WramCell<$ty> = $crate::wram::WramCell::new();
        )+
    };
}
