#[macro_export]
macro_rules! interrupt_mod {
    ($($irq:ident),* $(,)?) => {
        pub mod interrupt {
            pub use $crate::pac::Interrupt;

            pub mod typelevel {
                pub trait Interrupt: Copy + Clone + 'static {
                    const NUMBER: u16;
                }

                $(
                    #[derive(Copy, Clone)]
                    #[allow(non_camel_case_types)]
                    pub struct $irq;

                    impl Interrupt for $irq {
                        const NUMBER: u16 = $crate::pac::Interrupt::$irq as u16;
                    }
                )*
            }
        }
    };
}
