#[macro_export]
macro_rules! interrupt_mod {
    ($($irq:ident),* $(,)?) => {
        /// Interrupt definitions and compile-time binding traits.
        pub mod interrupt {
            pub use $crate::pac::Interrupt;

            /// Type-level interrupt markers and handler binding traits.
            pub mod typelevel {
                trait SealedInterrupt {}

                #[allow(private_bounds)]
                pub trait Interrupt: SealedInterrupt + Copy + Clone + 'static {
                    const IRQ: super::Interrupt;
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
