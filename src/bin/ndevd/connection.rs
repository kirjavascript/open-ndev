use ndev::{NDEV_DI_PID, NDEV_EXI_PID, NDEV_VID};
use std::time::{Duration, Instant};

type Address = (u8, u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kit {
    di: Address,
    exi: [Address; 2],
    pub cold: bool,
    pub ready: bool,
}

impl Kit {
    pub fn detect() -> ndev::Result<Option<Self>> {
        let mut devices = Vec::new();
        for device in rusb::devices()?.iter() {
            let Ok(desc) = device.device_descriptor() else {
                continue;
            };
            if desc.vendor_id() == NDEV_VID
                && matches!(desc.product_id(), NDEV_DI_PID | NDEV_EXI_PID)
            {
                let version = desc.device_version();
                devices.push((
                    desc.product_id(),
                    (device.bus_number(), device.address()),
                    version.minor() == 0 && version.sub_minor() == 0,
                ));
            }
        }
        Ok(Self::from_devices(devices))
    }

    fn from_devices(mut devices: Vec<(u16, Address, bool)>) -> Option<Self> {
        devices.sort_unstable();
        // Do not combine bridges from multiple kits or depend on USB enumeration order.
        match devices.as_slice() {
            &[(NDEV_EXI_PID, a, x), (NDEV_EXI_PID, b, y), (NDEV_DI_PID, di, z)] => Some(Self {
                di,
                exi: [a, b],
                cold: x && y && z,
                ready: !x && !y && !z,
            }),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct Retry {
    seen: Option<(Kit, Instant)>,
    failures: u32,
}

impl Retry {
    pub fn ready(&mut self, kit: Option<Kit>, now: Instant) -> bool {
        let Some(kit) = kit else {
            *self = Self::default();
            return false;
        };
        if let Some((last, since)) = self.seen {
            if last == kit {
                let delay = match self.failures {
                    0 => Duration::from_millis(100),
                    n => Duration::from_secs(1 << n.min(3)),
                };
                return now.duration_since(since) >= delay;
            }
            self.failures = 0;
        }
        self.seen = Some((kit, now));
        false
    }

    pub fn failed(&mut self, connected: bool) {
        self.seen = None;
        self.failures = if connected {
            0
        } else {
            self.failures.saturating_add(1)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DI: (u16, Address, bool) = (NDEV_DI_PID, (1, 1), true);
    const A: (u16, Address, bool) = (NDEV_EXI_PID, (2, 3), false);
    const B: (u16, Address, bool) = (NDEV_EXI_PID, (1, 2), false);

    #[test]
    fn wait_for_exactly_one_complete_kit() {
        assert_eq!(Kit::from_devices(vec![A, B]), None);
        assert_eq!(Kit::from_devices(vec![DI, B]), None);
        assert_eq!(
            Kit::from_devices(vec![DI, A, B, (NDEV_DI_PID, (1, 4), true)]),
            None
        );
        let kit = Kit::from_devices(vec![DI, B, A]).unwrap();
        assert!(!kit.cold && !kit.ready);
        let cold = Kit::from_devices(vec![DI, (A.0, A.1, true), (B.0, B.1, true)]).unwrap();
        assert!(cold.cold && !cold.ready);
        assert_eq!(Some(kit), Kit::from_devices(vec![A, B, DI]));
        let warm = Kit::from_devices(vec![A, B, (NDEV_DI_PID, (1, 7), false)]).unwrap();
        assert!(warm.ready && !warm.cold);
        assert_ne!(warm, kit);
    }

    #[test]
    fn retries_back_off_but_a_new_power_cycle_does_not() {
        let kit = Kit::from_devices(vec![A, B, DI]);
        let mut retry = Retry::default();
        let t = Instant::now();
        let s = Duration::from_secs(1);
        assert!(!retry.ready(None, t));
        assert!(!retry.ready(kit, t));
        assert!(!retry.ready(kit, t + Duration::from_millis(99)));
        assert!(retry.ready(kit, t + Duration::from_millis(100)));
        retry.failed(false);
        assert!(!retry.ready(kit, t));
        assert!(!retry.ready(kit, t + s));
        assert!(retry.ready(kit, t + s * 2));
        for _ in 0..6 {
            retry.failed(false);
            assert!(!retry.ready(kit, t));
        }
        assert!(!retry.ready(kit, t + s * 7));
        assert!(retry.ready(kit, t + s * 8));
        assert!(!retry.ready(None, t + s * 9));
        assert!(!retry.ready(kit, t + s * 10));
        assert!(retry.ready(kit, t + s * 10 + Duration::from_millis(100)));
        let changed = Kit::from_devices(vec![DI, A, (NDEV_EXI_PID, (1, 9), false)]);
        assert!(!retry.ready(changed, t + s * 12));
        assert!(retry.ready(changed, t + s * 13));
    }
}
