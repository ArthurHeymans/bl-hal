//! Getting a lost station back on its network, a small step per poll so that other tasks keep
//! running.

use core::task::{Context, Poll};

use embassy_time_driver::{TICK_HZ, now, schedule_wake};

use super::{ApInfo, Credentials, Error, JoinEntropy, Wifi};

/// The network a station belongs to. [`super::WifiNetDriver::with_recovery`] uses it to find and
/// join an access point whenever there is no connection.
pub trait Network: Send {
    /// Whether `ap` belongs to this network and may be joined. The driver joins the strongest
    /// access point that does.
    fn accepts(&self, ap: &ApInfo) -> bool;

    /// What to join `ap` with. The random numbers must be new each time.
    fn credentials(&mut self, ap: &ApInfo) -> Result<(&Credentials<'_>, JoinEntropy), Error>;
}

/// How often to check on a connection, and how long it may be silent.
const HEALTH_SECS: u64 = 3;
/// How long the access point has to acknowledge a probe.
const PROBE_TICKS: u64 = TICK_HZ.div_ceil(4);
/// How long to listen on each channel. Beacons usually come every 102 ms.
const DWELL_TICKS: u64 = TICK_HZ * 3 / 20;
/// How long to wait for each answer during a join.
const ANSWER_TIMEOUT_MS: u32 = 750;
const MAX_DELAY_SECS: u64 = 32;

enum Phase {
    /// Connected, as far as we know. `probed` if we asked a silent access point for a sign of
    /// life.
    Up {
        probed: bool,
    },
    /// Waiting for the next attempt.
    Down,
    Scanning {
        channel: u8,
        best: Option<ApInfo>,
    },
    Joining,
}

pub(super) struct Recovery<'d> {
    network: &'d mut dyn Network,
    phase: Phase,
    /// When the phase has something to do.
    due: u64,
    /// Doubles with each failed attempt.
    delay_secs: u64,
    /// Try the last access point before scanning for others.
    retry_known: bool,
    /// What we heard on the current channel.
    heard: [ApInfo; 16],
    heard_count: usize,
}

impl<'d> Recovery<'d> {
    pub(super) fn new(network: &'d mut dyn Network) -> Self {
        Self {
            network,
            phase: Phase::Up { probed: false },
            due: now() + HEALTH_SECS * TICK_HZ,
            delay_secs: 1,
            retry_known: true,
            heard: [ApInfo::EMPTY; 16],
            heard_count: 0,
        }
    }

    pub(super) fn poll(&mut self, wifi: &mut Wifi<'_>, cx: &Context<'_>) {
        match &mut self.phase {
            // The stack has to see the link down at least once, to drop its DHCP lease.
            Phase::Up { .. } if !wifi.associated => self.lost(),
            Phase::Up { probed } => {
                if now() >= self.due {
                    if wifi.is_link_alive(HEALTH_SECS as u32 * 1000) {
                        *probed = false;
                        self.due = now() + HEALTH_SECS * TICK_HZ;
                    } else if !*probed && wifi.probe_link().is_ok() {
                        *probed = true;
                        self.due = now() + PROBE_TICKS;
                    } else {
                        wifi.reset_link();
                        self.lost();
                    }
                }
            }
            Phase::Down => {
                if now() >= self.due {
                    match wifi.last_ap {
                        Some(ap) if self.retry_known && self.network.accepts(&ap) => {
                            self.retry_known = false;
                            self.join(wifi, &ap);
                        }
                        _ => self.scan(wifi, 1, None),
                    }
                }
            }
            Phase::Scanning { channel, best } => {
                // Enough for the busiest 10 ms, without holding up others.
                for _ in 0..16 {
                    let Some(found) = wifi.poll_discovery(*channel) else {
                        break;
                    };
                    if let Some(ap) = found {
                        ap.add_to(&mut self.heard, &mut self.heard_count);
                    }
                }
                if now() >= self.due {
                    let (channel, mut best) = (*channel, *best);
                    for ap in &self.heard[..self.heard_count] {
                        if (1..=13).contains(&ap.channel)
                            && self.network.accepts(ap)
                            && best.is_none_or(|best| ap.rssi_dbm > best.rssi_dbm)
                        {
                            best = Some(*ap);
                        }
                    }
                    match (channel, best) {
                        (1..13, best) => self.scan(wifi, channel + 1, best),
                        (_, Some(ap)) => self.join(wifi, &ap),
                        (_, None) => self.failed(),
                    }
                }
            }
            Phase::Joining => match wifi.drain_join() {
                Poll::Pending => {}
                Poll::Ready(Ok(_)) => {
                    self.phase = Phase::Up { probed: false };
                    self.due = now() + HEALTH_SECS * TICK_HZ;
                    // The join took frames from the rings, which may have masked the interrupt.
                    cx.waker().wake_by_ref();
                }
                Poll::Ready(Err(_)) => self.failed(),
            },
        }
        let wake = match self.phase {
            Phase::Up { .. } | Phase::Down => self.due,
            Phase::Scanning { .. } => self.due.min(now() + TICK_HZ.div_ceil(100)),
            Phase::Joining => now() + TICK_HZ.div_ceil(1000),
        };
        schedule_wake(wake, cx.waker());
    }

    fn lost(&mut self) {
        self.phase = Phase::Down;
        self.delay_secs = 1;
        self.retry_known = true;
        self.due = now() + TICK_HZ;
    }

    fn failed(&mut self) {
        self.phase = Phase::Down;
        self.delay_secs = (self.delay_secs * 2).min(MAX_DELAY_SECS);
        self.due = now() + self.delay_secs * TICK_HZ;
    }

    fn scan(&mut self, wifi: &mut Wifi<'_>, channel: u8, best: Option<ApInfo>) {
        if wifi.start_discovery(channel).is_err() {
            return self.failed();
        }
        self.heard_count = 0;
        self.phase = Phase::Scanning { channel, best };
        self.due = now() + DWELL_TICKS;
    }

    fn join(&mut self, wifi: &mut Wifi<'_>, ap: &ApInfo) {
        let started = self
            .network
            .credentials(ap)
            .and_then(|(credentials, entropy)| {
                wifi.start_join(ap, credentials, entropy, ANSWER_TIMEOUT_MS)
            });
        match started {
            Ok(()) => self.phase = Phase::Joining,
            Err(_) => self.failed(),
        }
    }
}
