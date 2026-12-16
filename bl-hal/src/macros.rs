#[macro_export]
macro_rules! interrupt_mod {
    ($($irq:ident),* $(,)?) => {
        /// Interrupt definitions and compile-time binding traits.
        pub mod interrupt {
            pub use $crate::interrupt_ext::{InterruptExt, Priority, Trigger, reset_lines};
            pub use $crate::pac::Interrupt;

            /// Type-level interrupt markers and handler binding traits.
            pub mod typelevel {
                use super::InterruptExt as _;

                trait SealedInterrupt {}

                /// Type-level interrupt, with the [`InterruptExt`](super::InterruptExt)
                /// operations on [`Self::IRQ`].
                #[allow(private_bounds)]
                pub trait Interrupt: SealedInterrupt + Copy + Clone + 'static {
                    /// The interrupt line.
                    const IRQ: super::Interrupt;

                    /// Enable the interrupt.
                    ///
                    /// # Safety
                    /// See [`InterruptExt::enable`](super::InterruptExt::enable).
                    #[inline]
                    unsafe fn enable() {
                        unsafe { Self::IRQ.enable() }
                    }
                    /// Disable the interrupt.
                    #[inline]
                    fn disable() {
                        Self::IRQ.disable()
                    }
                    /// Whether the interrupt is enabled.
                    #[inline]
                    fn is_enabled() -> bool {
                        Self::IRQ.is_enabled()
                    }
                    /// Whether the interrupt is pending.
                    #[inline]
                    fn is_pending() -> bool {
                        Self::IRQ.is_pending()
                    }
                    /// Set the pending bit.
                    #[inline]
                    fn pend() {
                        Self::IRQ.pend()
                    }
                    /// Clear the pending bit.
                    #[inline]
                    fn unpend() {
                        Self::IRQ.unpend()
                    }
                    /// Current level.
                    #[inline]
                    fn get_priority() -> super::Priority {
                        Self::IRQ.get_priority()
                    }
                    /// Set the level.
                    #[inline]
                    fn set_priority(priority: super::Priority) {
                        Self::IRQ.set_priority(priority)
                    }
                    /// Set the trigger mode.
                    #[inline]
                    fn set_trigger(trigger: super::Trigger) {
                        Self::IRQ.set_trigger(trigger)
                    }
                }

                $(
                    #[derive(Copy, Clone)]
                    #[allow(non_camel_case_types)]
                    pub enum $irq {}
                    impl SealedInterrupt for $irq {}
                    impl Interrupt for $irq {
                        const IRQ: super::Interrupt = super::Interrupt::$irq;
                    }
                )*

                /// Interrupt handler implemented by HAL drivers.
                pub trait Handler<I: Interrupt> {
                    /// # Safety
                    /// Must only be called from the hardware interrupt handler for `I`.
                    unsafe fn on_interrupt();
                }

                /// Compile-time proof that interrupt `I` is bound to handler `H`.
                ///
                /// Use [`crate::bind_interrupts!`] to generate safe bindings.
                ///
                /// # Safety
                /// The implementor guarantees `H::on_interrupt()` is called whenever `I` fires.
                pub unsafe trait Binding<I: Interrupt, H: Handler<I>> {}
            }
        }
    };
}

/// Bind hardware interrupts to HAL driver handlers at compile time.
///
/// Generates the exported `__bl_irq_<IRQ>` entry point that overrides the weak
/// default in `IRQ_TABLE`, and implements `interrupt::typelevel::Binding`.
#[macro_export]
macro_rules! bind_interrupts {
    ($vis:vis struct $name:ident { $($irq:ident => $($handler:ty),+ ;)* }) => {
        #[derive(Copy, Clone)]
        $vis struct $name;

        $(
            #[allow(non_snake_case)]
            #[unsafe(export_name = concat!("__bl_irq_", stringify!($irq)))]
            unsafe extern "C" fn $irq() {
                $(
                    unsafe {
                        <$handler as $crate::interrupt::typelevel::Handler<
                            $crate::interrupt::typelevel::$irq,
                        >>::on_interrupt();
                    }
                )+
            }

            $(
                unsafe impl $crate::interrupt::typelevel::Binding<
                    $crate::interrupt::typelevel::$irq,
                    $handler,
                > for $name {}
            )+
        )*
    };
}
