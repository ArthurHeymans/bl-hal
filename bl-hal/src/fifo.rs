//! Moving slices through peripheral FIFOs.

use core::future::poll_fn;
use core::task::Poll;

use embassy_hal_internal::drop::OnDrop;
use embassy_sync::waitqueue::AtomicWaker;

/// Move items while the FIFO is ready. Returns true once `items` is empty.
///
/// The items are words to send for a TX FIFO and slots to fill for an RX FIFO, so a caller
/// keeps the iterator across calls instead of an index into the slice.
#[inline]
pub(crate) fn pump<I: ExactSizeIterator>(
    items: &mut I,
    ready: impl Fn() -> bool,
    mut transfer: impl FnMut(I::Item),
) -> bool {
    while items.len() != 0 && ready() {
        if let Some(item) = items.next() {
            transfer(item);
        }
    }
    items.len() == 0
}

/// Run `step` on `state` whenever the interrupt handler wakes `waker`, until it is ready.
///
/// `arm` unmasks the interrupt. The peripheral may have made progress just before that, so
/// `step` runs once more afterwards. `disarm` masks the interrupt when the wait ends, also when
/// the future is dropped early.
pub(crate) async fn wait_irq<S, R>(
    waker: &AtomicWaker,
    state: &mut S,
    step: impl Fn(&mut S) -> Poll<R>,
    arm: impl Fn(&S),
    disarm: impl FnOnce(),
) -> R {
    let _disarm = OnDrop::new(disarm);
    poll_fn(|cx| {
        waker.register(cx.waker());
        let progress = step(state);
        if progress.is_ready() {
            return progress;
        }
        arm(state);
        step(state)
    })
    .await
}
