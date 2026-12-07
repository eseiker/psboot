//! Microseconds as systemd-boot counts them for LoaderTimeInitUSec (src/boot/ticks.c): the CPU's counter from its
//! zero, its rate from the CPU or else a millisecond's Stall. Under uboot-shim from the shim's start instead (the
//! counter may have run long before it, as on a PS5 the console's own system); then in a virtual machine too, where
//! systemd-boot does not trust the counter to start at zero.
use uefi_raw::table::boot::BootServices;

#[derive(Clone, Copy)]
pub struct Clock {
    zero: u64,
    hz: u64,
}

impl Clock {
    /// For the counter `start` read at the stub's start; none where systemd-boot would have none.
    pub unsafe fn new(bs: &BootServices, start: u64) -> Option<Clock> {
        #[cfg(all(feature = "uboot", target_arch = "x86_64"))]
        let shim = crate::uboot::shim();
        #[cfg(not(all(feature = "uboot", target_arch = "x86_64")))]
        let shim = None;
        let zero = zero(start, shim, virtual_machine())?;
        let hz = match hz() {
            0 => {
                let t = ticks();
                let _ = unsafe { (bs.stall)(1000) };
                ticks().saturating_sub(t) * 1000
            }
            hz => hz,
        };
        (start != 0 && hz != 0).then_some(Clock { zero, hz })
    }

    /// Now, or the counter `t`.
    pub fn usec(&self, t: Option<u64>) -> u64 {
        usec(t.unwrap_or_else(ticks).saturating_sub(self.zero), self.hz)
    }
}

/// The counter's zero: the shim's start (`shim`, Some(0) when it did not say: this stub's `start`), else its own,
/// but not in a virtual machine.
fn zero(start: u64, shim: Option<u64>, vm: bool) -> Option<u64> {
    match shim {
        Some(s) if s != 0 && s <= start => Some(s),
        Some(_) => Some(start),
        None if vm => None,
        None => Some(0),
    }
}

fn usec(ticks: u64, hz: u64) -> u64 {
    (ticks as u128 * 1_000_000 / hz as u128) as u64
}

#[cfg(target_arch = "x86_64")]
pub fn ticks() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[cfg(target_arch = "aarch64")]
pub fn ticks() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) v) };
    v
}

/// The TSC's rate from CPUID's leaf 0x15 (Intel's only), else 0.
#[cfg(target_arch = "x86_64")]
fn hz() -> u64 {
    use core::arch::x86_64::__cpuid;
    let l0 = __cpuid(0);
    if l0.eax < 0x15 || [l0.ebx, l0.edx, l0.ecx] != [0x756e_6547, 0x4965_6e69, 0x6c65_746e] {
        return 0;
    }
    let l = __cpuid(0x15);
    let (den, num) = (l.eax as u64, l.ebx as u64);
    if den == 0 || num == 0 {
        return 0;
    }
    let crystal = match l.ecx as u64 {
        0 if l0.eax >= 0x16 => (__cpuid(0x16).eax as u64) * 1_000_000 * den / num,
        c => c,
    };
    crystal * num / den
}

#[cfg(target_arch = "aarch64")]
fn hz() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) v) };
    v
}

/// CPUID's hypervisor bit, as systemd-boot reads it (it also asks SMBIOS).
#[cfg(target_arch = "x86_64")]
fn virtual_machine() -> bool {
    core::arch::x86_64::__cpuid(1).ecx & 1 << 31 != 0
}

/// systemd-boot trusts arm64's counter everywhere.
#[cfg(target_arch = "aarch64")]
fn virtual_machine() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Text;

    #[test]
    fn microseconds() {
        assert_eq!(usec(3_000_000_000, 1_500_000_000), 2_000_000);
        // A day of a 5 GHz counter does not overflow on the way.
        assert_eq!(usec(5_000_000_000 * 86_400, 5_000_000_000), 86_400_000_000);
        let c = Clock { zero: 1000, hz: 1_000_000 };
        assert_eq!((c.usec(Some(1500)), c.usec(Some(10))), (500, 0));
    }

    #[test]
    fn zeros() {
        // The counter's own, as systemd-boot's; none in a virtual machine.
        assert_eq!((zero(500, None, false), zero(500, None, true)), (Some(0), None));
        // The shim's start, else this stub's, also in a virtual machine.
        assert_eq!((zero(500, Some(100), true), zero(500, Some(0), false)), (Some(100), Some(500)));
        // A start after this stub's is no shim's of this boot.
        assert_eq!(zero(500, Some(600), false), Some(500));
    }

    #[test]
    fn as_the_variable_holds_it() {
        let t = *Text::new().num(1234567, 1);
        assert_eq!(t.get(), &b"1234567\0".map(u16::from));
        assert_eq!(Text::new().num(0, 1).get(), &b"0\0".map(u16::from));
    }
}
