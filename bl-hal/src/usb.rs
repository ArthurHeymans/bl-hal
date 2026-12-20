//! USB 2.0 High-Speed / Full-Speed device driver (`embassy-usb-driver`) for BL616/BL618 USB v2 (FOTG210).

use core::cell::{Cell, UnsafeCell};
use core::future::poll_fn;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::task::Poll;

use critical_section::Mutex;

use embassy_sync::waitqueue::AtomicWaker;
use embassy_usb_driver::{
    Direction, EndpointAddress, EndpointAllocError, EndpointError, EndpointInfo, EndpointType,
    Event, Unsupported,
};

use crate::Peri;
use crate::dma::{fence_after_dma, fence_before_dma, uncached_addr};
use crate::interrupt::typelevel::{Binding, Handler, Interrupt as _, USB as UsbIrq};
use crate::pac;
use crate::peripherals::USB;

const NUM_DATA_EPS: usize = 4; // EP1..EP4 mapped 1:1 to FIFOs F0..F3
const SOF_TIMER_MASK_HS: u32 = 0x44C;
const SOF_TIMER_MASK_FS: u32 = 0x2710;

// ISG0 bits
const CX_SETUP_INT: u32 = 1 << 0;
// ISG2 bits
const USBRST_INT: u32 = 1 << 0;
const SUSP_INT: u32 = 1 << 1;
const RESM_INT: u32 = 1 << 2;
const TX0BYTE_INT: u32 = 1 << 5;
const RX0BYTE_INT: u32 = 1 << 6;
// ISG3 bits
const VDMA_CMPLT_CXF: u32 = 1 << 0;

// Software event bitmasks
const BUS_EVT_POWER: u32 = 1 << 0;
const BUS_EVT_RESET: u32 = 1 << 1;
const BUS_EVT_SUSPEND: u32 = 1 << 2;
const BUS_EVT_RESUME: u32 = 1 << 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ep0State {
    Idle,
    SetupPending,
    SetupReady,
    DataActive { len: u32 },
    DataDone { actual: u32 },
    ResetAbort,
}

#[repr(align(32))]
struct AlignedBuf<const N: usize>(UnsafeCell<[u8; N]>);
unsafe impl<const N: usize> Sync for AlignedBuf<N> {}

/// Static DMA buffers owned by the USB driver so VDMA never accesses caller stack/heap
/// memory (eliminating cancellation UAF) and accessed through the BL616 uncached OCRAM
/// alias (`0x2xxx_xxxx`) for D-cache coherence even on default cached `memory.x` layouts.
static SETUP_BUF: AlignedBuf<8> = AlignedBuf(UnsafeCell::new([0; 8]));
static EP0_BUF: AlignedBuf<64> = AlignedBuf(UnsafeCell::new([0; 64]));
static EP_BUFS: [AlignedBuf<512>; NUM_DATA_EPS] = [
    AlignedBuf(UnsafeCell::new([0; 512])),
    AlignedBuf(UnsafeCell::new([0; 512])),
    AlignedBuf(UnsafeCell::new([0; 512])),
    AlignedBuf(UnsafeCell::new([0; 512])),
];

/// Copy `src` into an uncached static DMA buffer and return its DMA address.
#[inline]
unsafe fn write_uncached_buf<const N: usize>(buf: &AlignedBuf<N>, src: &[u8]) -> u32 {
    let dst = uncached_addr(buf.0.get().cast::<u8>());
    for (i, &b) in src.iter().enumerate() {
        unsafe { dst.add(i).write_volatile(b) };
    }
    dst as u32
}

/// Copy `dst.len()` bytes out of an uncached static DMA buffer.
#[inline]
unsafe fn read_uncached_buf<const N: usize>(buf: &AlignedBuf<N>, dst: &mut [u8]) {
    let src = uncached_addr(buf.0.get().cast::<u8>());
    for (i, slot) in dst.iter_mut().enumerate() {
        *slot = unsafe { src.add(i).read_volatile() };
    }
}

static BUS_WAKER: AtomicWaker = AtomicWaker::new();
static BUS_EVENTS: AtomicU32 = AtomicU32::new(0);

static EP0_WAKER: AtomicWaker = AtomicWaker::new();
static EP0_STATE: Mutex<Cell<Ep0State>> = Mutex::new(Cell::new(Ep0State::Idle));

#[allow(clippy::declare_interior_mutable_const)]
const NEW_WAKER: AtomicWaker = AtomicWaker::new();
#[allow(clippy::declare_interior_mutable_const)]
const ZERO_U32: AtomicU32 = AtomicU32::new(0);

static EP_WAKERS: [AtomicWaker; NUM_DATA_EPS] = [NEW_WAKER; NUM_DATA_EPS];
static EP_ENABLED: AtomicU32 = AtomicU32::new(0);
static EP_DONE: AtomicU32 = AtomicU32::new(0);
static EP_XFER_LEN: [AtomicU32; NUM_DATA_EPS] = [ZERO_U32; NUM_DATA_EPS];
static EP_ACTUAL_LEN: [AtomicU32; NUM_DATA_EPS] = [ZERO_U32; NUM_DATA_EPS];

static HIGH_SPEED: AtomicBool = AtomicBool::new(false);

/// USB controller configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Config {
    /// Enable 480 Mbps High-Speed negotiation (when `false`, forces 12 Mbps Full-Speed
    /// for compatibility with standard 64-byte `embassy-usb` descriptors).
    pub high_speed: bool,
}

#[inline]
fn delay_us(us: u64) {
    #[cfg(feature = "time-driver-mtime")]
    {
        let ticks = us
            .saturating_mul(embassy_time_driver::TICK_HZ / 1_000_000)
            .max(1);
        let target = embassy_time_driver::now().saturating_add(ticks);
        while embassy_time_driver::now() < target {
            core::hint::spin_loop();
        }
    }
    #[cfg(not(feature = "time-driver-mtime"))]
    {
        for _ in 0..us.saturating_mul(40) {
            core::hint::spin_loop();
        }
    }
}

fn stop_all_vdma(usb: pac::usb::Usb) {
    usb.vdma_cxfps1().modify(|w| w.set_start(false));
    for fifo in 0..NUM_DATA_EPS {
        usb.vdma_fps(fifo).ps1().modify(|w| w.set_start(false));
    }
    usb.dev_isg3().write_value(0xffff_ffff);
}

fn reset_all_fifos() {
    let usb = pac::USB;
    for fifo in 0..NUM_DATA_EPS {
        usb.dev_fibc(fifo).modify(|w| w.set_ffrst(true));
    }
    usb.dev_cxcfe().modify(|w| w.set_cx_clr(true));
}

fn vdma_start_cxf(addr: u32, len: u32, is_write: bool) {
    let usb = pac::USB;
    usb.vdma_cxfps1().modify(|w| {
        w.set_len(len);
        w.set_io(false);
        w.set_vdma_type(is_write);
    });
    usb.vdma_cxfps2().write_value(addr);
    fence_before_dma();
    usb.vdma_cxfps1().modify(|w| w.set_start(true));
}

fn vdma_start_fifo(fifo: usize, addr: u32, len: u32, is_write: bool) {
    let f = pac::USB.vdma_fps(fifo);
    f.ps1().modify(|w| {
        w.set_len(len);
        w.set_io(false);
        w.set_vdma_type(is_write);
    });
    f.ps2().write_value(addr);
    fence_before_dma();
    f.ps1().modify(|w| w.set_start(true));
}

fn vdma_stop_fifo(fifo: usize) {
    let usb = pac::USB;
    usb.vdma_fps(fifo).ps1().modify(|w| w.set_start(false));
    usb.dev_fibc(fifo).modify(|w| w.set_ffrst(true));
    usb.dev_isg3().write_value(1u32 << (fifo + 1));
}

/// Interrupt handler for [`Driver`], bound to `USB` (IRQ 37) via [`crate::bind_interrupts!`].
pub struct InterruptHandler;

impl Handler<UsbIrq> for InterruptHandler {
    unsafe fn on_interrupt() {
        let usb = pac::USB;
        if !usb.glb_isr().read().dev_int() {
            return;
        }

        let igr = usb.dev_igr().read();

        // Handle bus reset before SETUP so a reset-epoch transition always stops VDMA first.
        if igr.int_g2() {
            let isg2 = usb.dev_isg2().read() & !usb.dev_misg2().read();
            if (isg2 & USBRST_INT) != 0 {
                usb.dev_isg2().write_value(isg2);
                stop_all_vdma(usb);
                reset_all_fifos();
                // Select SOF timer mask from actual negotiated link speed (2 = High-Speed).
                let is_hs = usb.otg_csr().read().spd_typ() == 2;
                usb.dev_smt().write_value(if is_hs {
                    SOF_TIMER_MASK_HS
                } else {
                    SOF_TIMER_MASK_FS
                });
                usb.dev_adr().write(|w| {
                    w.set_devadr(0);
                    w.set_aft_conf(false);
                });
                usb.dev_misg0().modify(|w| *w &= !CX_SETUP_INT);
                EP_ENABLED.store(0, Ordering::Release);
                EP_DONE.store(0, Ordering::Release);
                critical_section::with(|cs| {
                    EP0_STATE.borrow(cs).set(Ep0State::ResetAbort);
                });
                BUS_EVENTS.fetch_or(BUS_EVT_RESET, Ordering::Release);
                BUS_WAKER.wake();
                EP0_WAKER.wake();
                for w in &EP_WAKERS {
                    w.wake();
                }
                // Skip G0/G3 handling on reset so pre-reset SETUP/VDMA completions cannot fire.
                return;
            }
            if (isg2 & SUSP_INT) != 0 {
                reset_all_fifos();
                BUS_EVENTS.fetch_or(BUS_EVT_SUSPEND, Ordering::Release);
                BUS_WAKER.wake();
            }
            if (isg2 & RESM_INT) != 0 {
                BUS_EVENTS.fetch_or(BUS_EVT_RESUME, Ordering::Release);
                BUS_WAKER.wake();
            }
            if (isg2 & TX0BYTE_INT) != 0 {
                let txz = usb.dev_txz().read();
                if txz != 0 {
                    usb.dev_txz().write_value(txz);
                    for fifo in 0..NUM_DATA_EPS {
                        if (txz & (1 << fifo)) != 0 {
                            EP_ACTUAL_LEN[fifo].store(0, Ordering::Release);
                            EP_DONE.fetch_or(1 << fifo, Ordering::Release);
                            EP_WAKERS[fifo].wake();
                        }
                    }
                }
            }
            if (isg2 & RX0BYTE_INT) != 0 {
                let rxz = usb.dev_rxz().read();
                if rxz != 0 {
                    usb.dev_rxz().write_value(rxz);
                    for fifo in 0..NUM_DATA_EPS {
                        if (rxz & (1 << fifo)) != 0 {
                            // Reset FIFO to clear any armed VDMA before completing the ZLP read.
                            usb.dev_fibc(fifo).modify(|w| w.set_ffrst(true));
                            EP_ACTUAL_LEN[fifo].store(0, Ordering::Release);
                            EP_DONE.fetch_or(1 << fifo, Ordering::Release);
                            EP_WAKERS[fifo].wake();
                        }
                    }
                }
            }
            if isg2 != 0 {
                usb.dev_isg2().write_value(isg2);
            }
        }

        if igr.int_g0() {
            let isg0 = usb.dev_isg0().read() & !usb.dev_misg0().read();
            if (isg0 & CX_SETUP_INT) != 0 {
                // Mask CX_SETUP_INT until ControlPipe::setup() consumes SETUP_BUF so a
                // back-to-back SETUP cannot race on the 8-byte buffer.
                usb.dev_misg0().modify(|w| *w |= CX_SETUP_INT);
                // Stop any in-flight CXF data VDMA and clear stale completion before launching
                // the 8-byte SETUP VDMA; completion is handled by `VDMA_CMPLT_CXF` in group 3.
                usb.vdma_cxfps1().modify(|w| w.set_start(false));
                usb.dev_isg3().write_value(VDMA_CMPLT_CXF);
                critical_section::with(|cs| {
                    EP0_STATE.borrow(cs).set(Ep0State::SetupPending);
                });
                let setup_dma = uncached_addr(SETUP_BUF.0.get().cast::<u8>()) as u32;
                vdma_start_cxf(setup_dma, 8, false);
                EP0_WAKER.wake();
            }
        }

        if igr.int_g3() {
            let isg3 = usb.dev_isg3().read() & !usb.dev_misg3().read();
            if isg3 != 0 {
                usb.dev_isg3().write_value(isg3);
            }
            if (isg3 & VDMA_CMPLT_CXF) != 0 {
                let wake = critical_section::with(|cs| {
                    let cell = EP0_STATE.borrow(cs);
                    match cell.get() {
                        Ep0State::SetupPending => {
                            fence_after_dma();
                            cell.set(Ep0State::SetupReady);
                            true
                        }
                        Ep0State::DataActive { len } => {
                            let remain = usb.vdma_cxfps1().read().len();
                            cell.set(Ep0State::DataDone {
                                actual: len.saturating_sub(remain),
                            });
                            true
                        }
                        _ => false,
                    }
                });
                if wake {
                    EP0_WAKER.wake();
                }
            }
            for fifo in 0..NUM_DATA_EPS {
                if (isg3 & (1 << (fifo + 1))) != 0 {
                    let remain = usb.vdma_fps(fifo).ps1().read().len();
                    let total = EP_XFER_LEN[fifo].load(Ordering::Acquire);
                    EP_ACTUAL_LEN[fifo].store(total.saturating_sub(remain), Ordering::Release);
                    EP_DONE.fetch_or(1 << fifo, Ordering::Release);
                    EP_WAKERS[fifo].wake();
                }
            }
        }
    }
}

fn phy_and_clock_init() {
    // Enable USB 2.0 AHB gates (GLB_CGEN_CFG1 bit 13 = USB20_SDU, GLB_CGEN_CFG2 bit 19 = EXT_USB)
    // and USB PLL divider from Wi-Fi PLL.
    critical_section::with(|_| {
        pac::GLB.cgen_cfg1().modify(|w| w.set_usb(true));
        pac::GLB.cgen_cfg2().modify(|w| w.set_usb(true));
        pac::GLB
            .wifi_pll_cfg10()
            .modify(|w| w.set_pu_usbpll_mmdiv(true));
    });
    delay_us(3);
    critical_section::with(|_| {
        pac::GLB
            .wifi_pll_cfg10()
            .modify(|w| w.set_usbpll_rstb(true));
    });
    delay_us(2);
    critical_section::with(|_| {
        pac::GLB
            .wifi_pll_cfg10()
            .modify(|w| w.set_usbpll_rstb(false));
    });
    delay_us(2);
    critical_section::with(|_| {
        pac::GLB
            .wifi_pll_cfg10()
            .modify(|w| w.set_usbpll_rstb(true));
    });

    // Power-cycle the USB PHY briefly so the host hub detects a clean disconnect
    // if the BootROM had already enumerated USB ISP before handoff.
    let pds = pac::PDS;
    pds.usb_phy_ctrl().modify(|w| {
        w.set_pu_usb20_psw(false);
        w.set_ponrst(false);
    });
    pds.usb_ctl().modify(|w| {
        w.set_sw_rst_n(false);
        w.set_ext_susp_n(false);
    });
    delay_us(50_000);

    // BL616 USB PHY power-on sequence (exact bouffalo_sdk bflb_usb_phy_init).
    pds.usb_phy_ctrl().modify(|w| w.set_xtlsel(0));
    pds.usb_phy_ctrl().modify(|w| w.set_pu_usb20_psw(true));
    pds.usb_phy_ctrl().modify(|w| w.set_ponrst(true));
    delay_us(2);

    pds.usb_ctl().modify(|w| w.set_sw_rst_n(false));
    delay_us(2);
    pds.usb_ctl().modify(|w| w.set_ext_susp_n(true));
    delay_us(3_000);
    pds.usb_ctl().modify(|w| w.set_sw_rst_n(true));
    delay_us(2_000);
}

fn configure_endpoint_hw(info: &EndpointInfo, enabled: bool) {
    let ep_idx = info.addr.index();
    if ep_idx == 0 || ep_idx > NUM_DATA_EPS {
        return;
    }
    let fifo = ep_idx - 1;
    let usb = pac::USB;

    if info.addr.is_out() {
        usb.dev_outmps(fifo).modify(|w| {
            w.set_maxps(info.max_packet_size);
            w.set_stl(false);
            w.set_rstg(true);
        });
        usb.dev_outmps(fifo).modify(|w| w.set_rstg(false));
    } else {
        usb.dev_inmps(fifo).modify(|w| {
            w.set_maxps(info.max_packet_size);
            w.set_tx_num_hbw(0);
            w.set_stl(false);
            w.set_rstg(true);
        });
        usb.dev_inmps(fifo).modify(|w| w.set_rstg(false));
    }

    // Map EP(ep_idx) -> FIFO(fifo) in DEV_EPMAP0.
    let epmap_shift = fifo * 8;
    let mut epmap = usb.dev_epmap0().read();
    epmap &= !(0xff << epmap_shift);
    epmap |= (fifo as u32) << epmap_shift;
    epmap |= (fifo as u32) << (epmap_shift + 4);
    usb.dev_epmap0().write_value(epmap);

    // Map FIFO(fifo) -> EP(ep_idx), direction (0=OUT, 1=IN) in DEV_FMAP.
    let dir_bits: u32 = if info.addr.is_in() { 1 } else { 0 };
    let fmap_shift = fifo * 8;
    let mut fmap = usb.dev_fmap().read();
    fmap &= !(0x3f << fmap_shift);
    fmap |= (ep_idx as u32) << fmap_shift;
    fmap |= dir_bits << (fmap_shift + 4);
    usb.dev_fmap().write_value(fmap);

    // Configure FIFO type, single 512B block, and enable bit in DEV_FCFG.
    let fcfg_shift = fifo * 8;
    let mut fcfg = usb.dev_fcfg().read();
    fcfg &= !(0x3f << fcfg_shift);
    fcfg |= (info.ep_type as u32) << fcfg_shift;
    if enabled {
        fcfg |= 1 << (fcfg_shift + 5);
    }
    usb.dev_fcfg().write_value(fcfg);
    usb.dev_fibc(fifo).modify(|w| w.set_ffrst(true));

    if enabled {
        usb.dev_adr().modify(|w| w.set_aft_conf(true));
        EP_ENABLED.fetch_or(1 << fifo, Ordering::Release);
    } else {
        EP_ENABLED.fetch_and(!(1 << fifo), Ordering::AcqRel);
    }
    EP_DONE.fetch_and(!(1 << fifo), Ordering::AcqRel);
    EP_WAKERS[fifo].wake();
}

/// BL616/BL618 USB device driver implementing [`embassy_usb_driver::Driver`].
pub struct Driver<'d> {
    _peri: Peri<'d, USB>,
    config: Config,
    alloc: [Option<EndpointInfo>; NUM_DATA_EPS],
}

impl<'d> Driver<'d> {
    /// Create a new USB device driver bound to `USB` (IRQ 37).
    pub fn new(
        peri: Peri<'d, USB>,
        _irq: impl Binding<UsbIrq, InterruptHandler>,
        config: Config,
    ) -> Self {
        Self {
            _peri: peri,
            config,
            alloc: [None; NUM_DATA_EPS],
        }
    }

    fn alloc_ep(
        &mut self,
        dir: Direction,
        ep_type: EndpointType,
        ep_addr: Option<EndpointAddress>,
        max_packet_size: u16,
        interval_ms: u8,
    ) -> Result<EndpointInfo, EndpointAllocError> {
        let max_allowed = if self.config.high_speed { 512 } else { 64 };
        if max_packet_size > max_allowed {
            return Err(EndpointAllocError);
        }
        let slot = if let Some(addr) = ep_addr {
            let idx = addr.index();
            if idx == 0 || idx > NUM_DATA_EPS || addr.direction() != dir {
                return Err(EndpointAllocError);
            }
            if self.alloc[idx - 1].is_some() {
                return Err(EndpointAllocError);
            }
            idx - 1
        } else {
            self.alloc
                .iter()
                .position(Option::is_none)
                .ok_or(EndpointAllocError)?
        };

        let info = EndpointInfo {
            addr: EndpointAddress::from_parts(slot + 1, dir),
            ep_type,
            max_packet_size,
            interval_ms,
        };
        self.alloc[slot] = Some(info);
        Ok(info)
    }
}

impl<'d> embassy_usb_driver::Driver<'d> for Driver<'d> {
    type EndpointOut = Endpoint<'d, Out>;
    type EndpointIn = Endpoint<'d, In>;
    type ControlPipe = ControlPipe<'d>;
    type Bus = Bus<'d>;

    fn alloc_endpoint_out(
        &mut self,
        ep_type: EndpointType,
        ep_addr: Option<EndpointAddress>,
        max_packet_size: u16,
        interval_ms: u8,
    ) -> Result<Self::EndpointOut, EndpointAllocError> {
        let info = self.alloc_ep(
            Direction::Out,
            ep_type,
            ep_addr,
            max_packet_size,
            interval_ms,
        )?;
        Ok(Endpoint {
            info,
            _lifetime: PhantomData,
            _dir: PhantomData,
        })
    }

    fn alloc_endpoint_in(
        &mut self,
        ep_type: EndpointType,
        ep_addr: Option<EndpointAddress>,
        max_packet_size: u16,
        interval_ms: u8,
    ) -> Result<Self::EndpointIn, EndpointAllocError> {
        let info = self.alloc_ep(
            Direction::In,
            ep_type,
            ep_addr,
            max_packet_size,
            interval_ms,
        )?;
        Ok(Endpoint {
            info,
            _lifetime: PhantomData,
            _dir: PhantomData,
        })
    }

    fn start(self, control_max_packet_size: u16) -> (Self::Bus, Self::ControlPipe) {
        HIGH_SPEED.store(self.config.high_speed, Ordering::Relaxed);
        // Signal initial VBUS power so embassy-usb transitions Unpowered -> enable().
        BUS_EVENTS.store(BUS_EVT_POWER, Ordering::Release);
        (
            Bus {
                _peri: self._peri,
                high_speed: self.config.high_speed,
                endpoints: self.alloc,
            },
            ControlPipe {
                max_packet_size: usize::from(control_max_packet_size),
                _lifetime: PhantomData,
            },
        )
    }
}

/// Marker for OUT endpoints.
pub struct Out;
/// Marker for IN endpoints.
pub struct In;

/// USB data endpoint (`EP1..EP4`), parameterized by [`In`] or [`Out`].
pub struct Endpoint<'d, D> {
    info: EndpointInfo,
    _lifetime: PhantomData<&'d ()>,
    _dir: PhantomData<D>,
}

impl<D> embassy_usb_driver::Endpoint for Endpoint<'_, D> {
    fn info(&self) -> &EndpointInfo {
        &self.info
    }

    async fn wait_enabled(&mut self) {
        let fifo = self.info.addr.index() - 1;
        let bit = 1u32 << fifo;
        poll_fn(|cx| {
            EP_WAKERS[fifo].register(cx.waker());
            if (EP_ENABLED.load(Ordering::Acquire) & bit) != 0 {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

struct FifoVdmaGuard {
    fifo: usize,
    armed: bool,
}

impl FifoVdmaGuard {
    fn new(fifo: usize) -> Self {
        Self { fifo, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for FifoVdmaGuard {
    fn drop(&mut self) {
        if self.armed {
            let bit = 1u32 << self.fifo;
            critical_section::with(|_| {
                vdma_stop_fifo(self.fifo);
                EP_DONE.fetch_and(!bit, Ordering::AcqRel);
            });
        }
    }
}

impl embassy_usb_driver::EndpointOut for Endpoint<'_, Out> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, EndpointError> {
        let fifo = self.info.addr.index() - 1;
        let bit = 1u32 << fifo;
        if (EP_ENABLED.load(Ordering::Acquire) & bit) == 0 {
            return Err(EndpointError::Disabled);
        }
        let mps = usize::from(self.info.max_packet_size);
        if buf.len() < mps {
            return Err(EndpointError::BufferOverflow);
        }

        EP_DONE.fetch_and(!bit, Ordering::AcqRel);
        EP_XFER_LEN[fifo].store(mps as u32, Ordering::Release);
        let dma_ptr = uncached_addr(EP_BUFS[fifo].0.get().cast::<u8>()) as u32;
        let mut guard = FifoVdmaGuard::new(fifo);
        vdma_start_fifo(fifo, dma_ptr, mps as u32, false);

        let res = poll_fn(|cx| {
            EP_WAKERS[fifo].register(cx.waker());
            if (EP_ENABLED.load(Ordering::Acquire) & bit) == 0 {
                return Poll::Ready(Err(EndpointError::Disabled));
            }
            if (EP_DONE.fetch_and(!bit, Ordering::AcqRel) & bit) != 0 {
                fence_after_dma();
                let n = (EP_ACTUAL_LEN[fifo].load(Ordering::Acquire) as usize).min(buf.len());
                unsafe { read_uncached_buf(&EP_BUFS[fifo], &mut buf[..n]) };
                return Poll::Ready(Ok(n));
            }
            Poll::Pending
        })
        .await;
        if res.is_ok() {
            guard.disarm();
        }
        res
    }
}

impl embassy_usb_driver::EndpointIn for Endpoint<'_, In> {
    async fn write(&mut self, buf: &[u8]) -> Result<(), EndpointError> {
        let fifo = self.info.addr.index() - 1;
        let bit = 1u32 << fifo;
        if (EP_ENABLED.load(Ordering::Acquire) & bit) == 0 {
            return Err(EndpointError::Disabled);
        }
        if buf.len() > usize::from(self.info.max_packet_size) {
            return Err(EndpointError::BufferOverflow);
        }

        EP_DONE.fetch_and(!bit, Ordering::AcqRel);
        let mut guard = FifoVdmaGuard::new(fifo);
        if buf.is_empty() {
            pac::USB.dev_inmps(fifo).modify(|w| w.set_tx0byte(true));
        } else {
            let dma_ptr = unsafe { write_uncached_buf(&EP_BUFS[fifo], buf) };
            EP_XFER_LEN[fifo].store(buf.len() as u32, Ordering::Release);
            vdma_start_fifo(fifo, dma_ptr, buf.len() as u32, true);
        }

        let res = poll_fn(|cx| {
            EP_WAKERS[fifo].register(cx.waker());
            if (EP_ENABLED.load(Ordering::Acquire) & bit) == 0 {
                return Poll::Ready(Err(EndpointError::Disabled));
            }
            if (EP_DONE.fetch_and(!bit, Ordering::AcqRel) & bit) != 0 {
                return Poll::Ready(Ok(()));
            }
            Poll::Pending
        })
        .await;
        if res.is_ok() {
            guard.disarm();
        }
        res
    }
}

/// USB EP0 control pipe.
pub struct ControlPipe<'d> {
    max_packet_size: usize,
    _lifetime: PhantomData<&'d ()>,
}

struct CxfVdmaGuard {
    armed: bool,
}

impl CxfVdmaGuard {
    fn new() -> Self {
        Self { armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CxfVdmaGuard {
    fn drop(&mut self) {
        if self.armed {
            critical_section::with(|cs| {
                let cell = EP0_STATE.borrow(cs);
                // Only stop the CXF engine if this data transfer still owns it.
                if matches!(
                    cell.get(),
                    Ep0State::DataActive { .. } | Ep0State::DataDone { .. }
                ) {
                    let usb = pac::USB;
                    usb.vdma_cxfps1().modify(|w| w.set_start(false));
                    usb.dev_isg3().write_value(VDMA_CMPLT_CXF);
                    cell.set(Ep0State::Idle);
                }
            });
        }
    }
}

impl embassy_usb_driver::ControlPipe for ControlPipe<'_> {
    fn max_packet_size(&self) -> usize {
        self.max_packet_size
    }

    async fn setup(&mut self) -> [u8; 8] {
        poll_fn(|cx| {
            EP0_WAKER.register(cx.waker());
            let pkt = critical_section::with(|cs| {
                let cell = EP0_STATE.borrow(cs);
                match cell.get() {
                    Ep0State::SetupReady => {
                        let mut pkt = [0u8; 8];
                        unsafe { read_uncached_buf(&SETUP_BUF, &mut pkt) };
                        cell.set(Ep0State::Idle);
                        pac::USB.dev_misg0().modify(|w| *w &= !CX_SETUP_INT);
                        Some(pkt)
                    }
                    Ep0State::ResetAbort => {
                        cell.set(Ep0State::Idle);
                        None
                    }
                    _ => None,
                }
            });
            match pkt {
                Some(pkt) => Poll::Ready(pkt),
                None => Poll::Pending,
            }
        })
        .await
    }

    async fn data_out(
        &mut self,
        buf: &mut [u8],
        _first: bool,
        _last: bool,
    ) -> Result<usize, EndpointError> {
        let len = buf.len().min(self.max_packet_size).min(64);
        if len == 0 {
            return Ok(0);
        }
        let dma_ptr = uncached_addr(EP0_BUF.0.get().cast::<u8>()) as u32;
        let started = critical_section::with(|cs| {
            let cell = EP0_STATE.borrow(cs);
            if cell.get() != Ep0State::Idle {
                return false;
            }
            cell.set(Ep0State::DataActive { len: len as u32 });
            vdma_start_cxf(dma_ptr, len as u32, false);
            true
        });
        if !started {
            return Err(EndpointError::Disabled);
        }
        let mut guard = CxfVdmaGuard::new();

        let res = poll_fn(|cx| {
            EP0_WAKER.register(cx.waker());
            critical_section::with(|cs| {
                let cell = EP0_STATE.borrow(cs);
                match cell.get() {
                    Ep0State::DataDone { actual } => {
                        cell.set(Ep0State::Idle);
                        fence_after_dma();
                        let n = (actual as usize).min(len);
                        unsafe { read_uncached_buf(&EP0_BUF, &mut buf[..n]) };
                        Poll::Ready(Ok(n))
                    }
                    Ep0State::DataActive { .. } => Poll::Pending,
                    _ => Poll::Ready(Err(EndpointError::Disabled)),
                }
            })
        })
        .await;
        if res.is_ok() {
            guard.disarm();
        }
        res
    }

    async fn data_in(
        &mut self,
        data: &[u8],
        _first: bool,
        last: bool,
    ) -> Result<(), EndpointError> {
        if !data.is_empty() {
            let len = data.len().min(self.max_packet_size).min(64);
            let started = critical_section::with(|cs| {
                let cell = EP0_STATE.borrow(cs);
                if cell.get() != Ep0State::Idle {
                    return false;
                }
                let dma_ptr = unsafe { write_uncached_buf(&EP0_BUF, &data[..len]) };
                cell.set(Ep0State::DataActive { len: len as u32 });
                vdma_start_cxf(dma_ptr, len as u32, true);
                true
            });
            if !started {
                return Err(EndpointError::Disabled);
            }
            let mut guard = CxfVdmaGuard::new();

            let res = poll_fn(|cx| {
                EP0_WAKER.register(cx.waker());
                critical_section::with(|cs| {
                    let cell = EP0_STATE.borrow(cs);
                    match cell.get() {
                        Ep0State::DataDone { .. } => {
                            cell.set(Ep0State::Idle);
                            Poll::Ready(Ok(()))
                        }
                        Ep0State::DataActive { .. } => Poll::Pending,
                        _ => Poll::Ready(Err(EndpointError::Disabled)),
                    }
                })
            })
            .await;
            if res.is_ok() {
                guard.disarm();
            }
            res?;
        }
        if last {
            let ok = critical_section::with(|cs| {
                if EP0_STATE.borrow(cs).get() != Ep0State::Idle {
                    return false;
                }
                pac::USB.dev_cxcfe().modify(|w| w.set_cx_done(true));
                true
            });
            if !ok {
                return Err(EndpointError::Disabled);
            }
        }
        Ok(())
    }

    async fn accept(&mut self) {
        critical_section::with(|cs| {
            if EP0_STATE.borrow(cs).get() == Ep0State::Idle {
                pac::USB.dev_cxcfe().modify(|w| w.set_cx_done(true));
            }
        });
    }

    async fn reject(&mut self) {
        // Set CX_DONE alongside CX_STL per bouffalo_sdk bflb_usb_v2.c so subsequent
        // control transfers are not ignored until the next bus reset.
        critical_section::with(|cs| {
            if EP0_STATE.borrow(cs).get() == Ep0State::Idle {
                pac::USB.dev_cxcfe().modify(|w| {
                    w.set_cx_stl(true);
                    w.set_cx_done(true);
                });
            }
        });
    }

    async fn accept_set_address(&mut self, addr: u8) {
        // FOTG210 latches DEV_ADR after the status stage completes once CX_DONE is set.
        critical_section::with(|cs| {
            if EP0_STATE.borrow(cs).get() == Ep0State::Idle {
                pac::USB.dev_adr().modify(|w| w.set_devadr(addr & 0x7f));
                pac::USB.dev_cxcfe().modify(|w| w.set_cx_done(true));
            }
        });
    }
}

/// USB bus controller.
pub struct Bus<'d> {
    _peri: Peri<'d, USB>,
    high_speed: bool,
    endpoints: [Option<EndpointInfo>; NUM_DATA_EPS],
}

impl embassy_usb_driver::Bus for Bus<'_> {
    async fn enable(&mut self) {
        BUS_EVENTS.store(0, Ordering::Release);
        critical_section::with(|cs| {
            EP0_STATE.borrow(cs).set(Ep0State::Idle);
        });
        EP_ENABLED.store(0, Ordering::Release);
        EP_DONE.store(0, Ordering::Release);

        phy_and_clock_init();

        // Force device mode (B-device).
        pac::PDS.usb_ctl().modify(|w| w.set_iddig(true));

        let usb = pac::USB;
        usb.dev_ctl().modify(|w| w.set_glint_en(false));
        usb.phy_tst().modify(|w| w.set_unplug(true));
        // Hold D+ pull-up disconnected long enough for the host hub to detect
        // disconnect if the BootROM had already enumerated USB ISP.
        delay_us(50_000);
        usb.dev_ctl().modify(|w| {
            w.set_cap_rmwakup(false);
            w.set_chip_en(true);
            w.set_force_fs(!self.high_speed);
        });

        // Soft reset the device controller.
        usb.dev_ctl().modify(|w| w.set_sfrst(true));
        while usb.dev_ctl().read().sfrst() {
            core::hint::spin_loop();
        }

        usb.dev_adr().modify(|w| {
            w.set_devadr(0);
            w.set_aft_conf(false);
        });
        usb.dev_smt().write_value(if self.high_speed {
            SOF_TIMER_MASK_HS
        } else {
            SOF_TIMER_MASK_FS
        });

        // Unmask SETUP in group 0; mask all legacy FIFO IRQs in group 1.
        usb.dev_misg0().write_value(!CX_SETUP_INT);
        usb.dev_misg1().write_value(0xffff_ffff);
        // Unmask Reset, Suspend, Resume, TX0BYTE, RX0BYTE in group 2.
        usb.dev_misg2()
            .write_value(!(USBRST_INT | SUSP_INT | RESM_INT | TX0BYTE_INT | RX0BYTE_INT));
        // Unmask VDMA complete for CXF and F0..F3 in group 3.
        usb.dev_misg3().write_value(!0x1f);

        // Unmask device interrupt groups 0, 2, 3 (group 1 legacy FIFO IRQs unused).
        usb.dev_migr().write(|w| {
            w.set_mint_g0(false);
            w.set_mint_g1(true);
            w.set_mint_g2(false);
            w.set_mint_g3(false);
            w.set_mint_g4(true);
        });

        // Route only device interrupts globally.
        usb.glb_int().write(|w| {
            w.set_mdev_int(false);
            w.set_motg_int(true);
            w.set_mhc_int(true);
        });

        usb.dev_isg2().write_value(0x3ff);
        usb.dev_isg3().write_value(0xffff_ffff);

        // Clear EP/FIFO maps before enabling VDMA.
        usb.dev_epmap0().write_value(0xffff_ffff);
        usb.dev_fmap().write_value(0x0f0f_0f0f);
        usb.dev_fcfg().write_value(0);

        usb.vdma_ctrl().modify(|w| w.set_en(true));
        usb.phy_tst().modify(|w| w.set_unplug(false));
        usb.hcmisc().modify(|w| {
            w.set_wkp_det_en(true);
            w.set_conn_det_en(true);
        });
        usb.dev_ctl().modify(|w| w.set_glint_en(true));

        unsafe { UsbIrq::enable() };
    }

    async fn disable(&mut self) {
        let usb = pac::USB;
        UsbIrq::disable();
        usb.dev_ctl().modify(|w| w.set_glint_en(false));
        usb.phy_tst().modify(|w| w.set_unplug(true));
        stop_all_vdma(usb);
        usb.vdma_ctrl().modify(|w| w.set_en(false));
        reset_all_fifos();

        EP_ENABLED.store(0, Ordering::Release);
        EP_DONE.store(0, Ordering::Release);
        critical_section::with(|cs| {
            EP0_STATE.borrow(cs).set(Ep0State::ResetAbort);
        });
        EP0_WAKER.wake();
        for w in &EP_WAKERS {
            w.wake();
        }

        let pds = pac::PDS;
        pds.usb_phy_ctrl().modify(|w| {
            w.set_xtlsel(0);
            w.set_pu_usb20_psw(false);
            w.set_ponrst(false);
        });
        pds.usb_ctl().modify(|w| w.set_ext_susp_n(false));
    }

    async fn poll(&mut self) -> Event {
        poll_fn(|cx| {
            BUS_WAKER.register(cx.waker());
            let ev = BUS_EVENTS.load(Ordering::Acquire);
            if (ev & BUS_EVT_POWER) != 0 {
                BUS_EVENTS.fetch_and(!BUS_EVT_POWER, Ordering::AcqRel);
                return Poll::Ready(Event::PowerDetected);
            }
            if (ev & BUS_EVT_RESET) != 0 {
                BUS_EVENTS.fetch_and(!BUS_EVT_RESET, Ordering::AcqRel);
                return Poll::Ready(Event::Reset);
            }
            if (ev & BUS_EVT_SUSPEND) != 0 {
                BUS_EVENTS.fetch_and(!BUS_EVT_SUSPEND, Ordering::AcqRel);
                return Poll::Ready(Event::Suspend);
            }
            if (ev & BUS_EVT_RESUME) != 0 {
                BUS_EVENTS.fetch_and(!BUS_EVT_RESUME, Ordering::AcqRel);
                return Poll::Ready(Event::Resume);
            }
            Poll::Pending
        })
        .await
    }

    fn endpoint_set_enabled(&mut self, ep_addr: EndpointAddress, enabled: bool) {
        let idx = ep_addr.index();
        if idx == 0 || idx > NUM_DATA_EPS {
            return;
        }
        if let Some(info) = self.endpoints[idx - 1]
            && info.addr == ep_addr
        {
            configure_endpoint_hw(&info, enabled);
        }
    }

    fn endpoint_set_stalled(&mut self, ep_addr: EndpointAddress, stalled: bool) {
        let idx = ep_addr.index();
        if idx == 0 || idx > NUM_DATA_EPS {
            return;
        }
        let fifo = idx - 1;
        if ep_addr.is_out() {
            pac::USB.dev_outmps(fifo).modify(|w| w.set_stl(stalled));
        } else {
            pac::USB.dev_inmps(fifo).modify(|w| w.set_stl(stalled));
        }
    }

    fn endpoint_is_stalled(&mut self, ep_addr: EndpointAddress) -> bool {
        let idx = ep_addr.index();
        if idx == 0 || idx > NUM_DATA_EPS {
            return false;
        }
        let fifo = idx - 1;
        if ep_addr.is_out() {
            pac::USB.dev_outmps(fifo).read().stl()
        } else {
            pac::USB.dev_inmps(fifo).read().stl()
        }
    }

    fn force_reset(&mut self) -> Result<(), Unsupported> {
        pac::USB.phy_tst().modify(|w| w.set_unplug(true));
        delay_us(10_000);
        pac::USB.phy_tst().modify(|w| w.set_unplug(false));
        Ok(())
    }

    async fn remote_wakeup(&mut self) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
}
