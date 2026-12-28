use super::super::{
    smc::{Smc, Value, error},
    types::*,
};
use crate::AppError;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Intel,
    /// Apple M1 and later. Writes follow the keys this SMC exposes, not the chip generation: some firmware needs
    /// the global `Ftst` unlock first, newer firmware has no `Ftst` at all (M5, and M1 Max on macOS 27).
    Apple,
    Unsupported,
}
impl Family {
    pub fn from_chip(chip: &str) -> Self {
        if !chip.starts_with("Apple") {
            return if chip.contains("Intel") {
                Self::Intel
            } else {
                Self::Unsupported
            };
        }
        let generation = chip
            .split_whitespace()
            .find_map(|part| part.strip_prefix('M').and_then(|s| s.parse::<u32>().ok()));
        if generation.is_some_and(|g| g >= 1) {
            Self::Apple
        } else {
            Self::Unsupported
        }
    }
    pub fn support(self, fan_count: usize) -> FanControlSupport {
        if fan_count == 0 || self == Self::Unsupported {
            FanControlSupport::Unsupported
        } else {
            FanControlSupport::Unverified
        }
    }
}
fn read_fan_rpm(smc: &mut dyn Smc, id: u32, suffix: &str) -> Option<u32> {
    smc.read(&format!("F{id:X}{suffix}"))
        .and_then(|v| v.number())
        .filter(|n| (0.0..=30000.0).contains(n))
        .map(|n| n.round() as u32)
}
fn read_fan_location(smc: &mut dyn Smc, id: u32) -> Option<String> {
    smc.read(&format!("F{id:X}ID"))
        .and_then(|v| {
            let bytes = if &v.kind == b"{fds" && v.bytes.len() > 4 {
                &v.bytes[4..]
            } else {
                &v.bytes[..]
            };
            std::str::from_utf8(bytes).ok().map(|s| {
                s.trim_matches(|c: char| c == '\0' || c.is_whitespace())
                    .to_owned()
            })
        })
        .filter(|s| !s.is_empty())
}
pub fn read_fans(smc: &mut dyn Smc) -> Option<Vec<FanState>> {
    let count = smc.read("FNum")?.number()?;
    if count.fract() != 0.0 || !(1.0..=16.0).contains(&count) {
        return None;
    }
    // Apple Silicon reports a mode key per fan; older Intel Macs only the FS! bitmask (read as Stats does).
    let mask = smc.read("FS! ").and_then(|v| v.number()).unwrap_or(0.0) as u32;
    let mut fans = vec![];
    for id in 0..count as u32 {
        let rpm = read_fan_rpm(smc, id, "Ac")?;
        let min_rpm = read_fan_rpm(smc, id, "Mn")?;
        let max_rpm = read_fan_rpm(smc, id, "Mx")?;
        if max_rpm == 0 || min_rpm > max_rpm {
            return None;
        }
        let location = read_fan_location(smc, id);
        let manual = read_fan_rpm(smc, id, "md")
            .or_else(|| read_fan_rpm(smc, id, "Md"))
            .unwrap_or(0)
            == 1
            || (mask >> id) & 1 == 1;
        fans.push(FanState {
            id,
            name: location.unwrap_or_else(|| format!("Fan {}", id + 1)),
            rpm,
            min_rpm,
            max_rpm,
            target_rpm: if manual {
                read_fan_rpm(smc, id, "Tg")
            } else {
                None
            },
            mode: if manual {
                FanMode::Manual
            } else {
                FanMode::Auto
            },
        });
    }
    Some(fans)
}
pub trait Hardware: Send {
    fn fans(&mut self) -> Result<Vec<FanState>, AppError>;
    fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError>;
    fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError>;
    fn reset(&mut self) -> Result<(), AppError>;
    /// Releases any global manual-control lock (such as Apple `Ftst`) once every fan has confirmed
    /// automatic mode, covering the case where a lagging mode readback caused `set_mode(..., Auto)`
    /// to defer releasing the lock.
    fn release_idle(&mut self) -> Result<(), AppError> {
        Ok(())
    }
    fn temperature(&mut self) -> Option<f64>;
    fn serious_pressure(&self) -> bool;
}
pub trait Delay: Send {
    fn wait(&mut self, millis: u64);
}
pub struct ThreadDelay;
impl Delay for ThreadDelay {
    fn wait(&mut self, millis: u64) {
        std::thread::sleep(std::time::Duration::from_millis(millis));
    }
}
/// Apple firmware can be busy for a moment, so its writes retry briefly, as in Stats (MIT). A full `Ftst` unlock
/// (≤1 s, 3 s for thermalmonitord to let go, ≤2 s for the mode) stays inside the App's 8-second XPC deadline.
const APPLE_TRIES: u32 = 10;
const RETRY_MS: u64 = 50;
const UNLOCK_TRIES: u32 = 20;
const UNLOCK_RETRY_MS: u64 = 100;
const UNLOCK_SETTLE_MS: u64 = 3000;
/// How long an unconfirmed Intel `FS! ` write stays overlaid on stale readbacks so a silently
/// ignored `FS! ` write cannot linger and re-enable another fan later.
const MASK_PENDING_TTL: std::time::Duration = std::time::Duration::from_secs(2);
pub struct SmcHardware<S: Smc, D: Delay> {
    pub smc: S,
    pub family: Family,
    pub delay: D,
    thermal_chip: String,
    temperature_keys: Vec<String>,
    known_ids: Vec<u32>,
    mode_keys: std::collections::BTreeMap<u32, String>,
    templates: std::collections::BTreeMap<String, Value>,
    /// Fans with an accepted manual mode write that has not yet been observed as manual (1) in SMC
    /// readback. Prevents a lagging readback (still showing 0 or 3) from skipping recovery in `reset()`
    /// or `set_mode(..., Auto)`, while clearing once confirmed so later system takeovers do not force
    /// writes to locked mode keys.
    pending_manual: std::collections::BTreeSet<u32>,
    /// Fans whose per-fan mode key (`F{id}md`/`F{id}Md`) has been observed as manual (`1`) since the
    /// last automatic transition, so a later non-manual read proves system takeover and clears any
    /// stale `pending_mask_set` bit for that fan even if `FS! ` silently ignored the write.
    confirmed_manual: std::collections::BTreeSet<u32>,
    /// Whether this instance has written Apple `Ftst=1` without yet observing it non-zero in readback.
    pending_ftst: bool,
    /// Intel `FS! ` bits written to 1 that have not yet been observed as 1 in SMC readback, bounded by
    /// `MASK_PENDING_TTL` so a silently ignored `FS! ` write cannot linger indefinitely.
    pending_mask_set: std::collections::BTreeMap<u32, std::time::Instant>,
    /// Intel `FS! ` bits written to 0 that have not yet been observed as 0 in SMC readback, bounded by
    /// `MASK_PENDING_TTL`, preventing consecutive auto writes or post-reset single-fan writes from
    /// re-enabling cleared fans from a stale `FS! ` read.
    pending_mask_clear: std::collections::BTreeMap<u32, std::time::Instant>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModeCheck {
    Auto,
    StillManual,
    Unreadable,
}
impl<S: Smc, D: Delay> SmcHardware<S, D> {
    pub fn new(mut smc: S, family: Family, delay: D) -> Self {
        let temperature_keys = if family == Family::Intel {
            smc.keys()
        } else {
            vec![]
        };
        let known_ids = read_fans(&mut smc)
            .unwrap_or_default()
            .iter()
            .map(|f| f.id)
            .collect();
        Self {
            smc,
            family,
            delay,
            thermal_chip: String::new(),
            temperature_keys,
            known_ids,
            mode_keys: Default::default(),
            templates: Default::default(),
            pending_manual: Default::default(),
            confirmed_manual: Default::default(),
            pending_ftst: false,
            pending_mask_set: Default::default(),
            pending_mask_clear: Default::default(),
        }
    }
    pub fn with_thermal_chip(mut self, chip: &str) -> Self {
        self.thermal_chip = chip.into();
        self
    }
    /// Fan count from SMC discovery (`FNum` and speed keys), independent of whether every per-fan
    /// mode key is currently readable so daemon startup can still initialize `Controller`, recover
    /// controllable fans, and release global locks (`Ftst` / `FS! `) even when one mode key fails.
    pub fn discover_fan_count(&mut self) -> Result<usize, AppError> {
        let fans = read_fans(&mut self.smc).ok_or_else(error)?;
        self.known_ids = fans.iter().map(|f| f.id).collect();
        Ok(fans.len())
    }
    fn prune_pending_masks(&mut self) {
        let now = std::time::Instant::now();
        self.pending_mask_set
            .retain(|_, at| now.saturating_duration_since(*at) < MASK_PENDING_TTL);
        self.pending_mask_clear
            .retain(|_, at| now.saturating_duration_since(*at) < MASK_PENDING_TTL);
    }
    fn mask_bits(map: &std::collections::BTreeMap<u32, std::time::Instant>) -> u32 {
        map.keys()
            .fold(0u32, |bits, &id| bits | 1u32.checked_shl(id).unwrap_or(0))
    }
    /// Reads a number and keeps the key's encoding, so a later restore still works when reads fail.
    fn read(&mut self, key: &str) -> Option<f64> {
        let value = self.smc.read(key)?;
        let number = value.number()?;
        self.templates.insert(key.into(), value);
        if key == "Ftst" && number != 0.0 {
            self.pending_ftst = false;
        } else if key == "FS! " {
            let bits = number as u32;
            self.pending_mask_set
                .retain(|&id, _| 1u32.checked_shl(id).is_some_and(|b| bits & b == 0));
            self.pending_mask_clear
                .retain(|&id, _| 1u32.checked_shl(id).is_some_and(|b| bits & b != 0));
        }
        Some(number)
    }
    fn write(&mut self, key: &str, n: u32, tries: u32, gap: u64) -> Result<(), AppError> {
        if let Some(value) = self.smc.read(key) {
            self.templates.insert(key.into(), value);
        }
        let bytes = self.templates.get(key).ok_or_else(error)?.encode(n)?;
        for attempt in 0..tries.max(1) {
            if attempt > 0 {
                self.delay.wait(gap);
            }
            if self.smc.write(key, &bytes).is_ok() {
                return Ok(());
            }
        }
        log::warn!(
            "SMC write {key}={n} failed ({})",
            self.smc.last_error().unwrap_or_default()
        );
        Err(error())
    }
    fn put(&mut self, key: &str, n: u32) -> Result<(), AppError> {
        let tries = if self.family == Family::Apple {
            APPLE_TRIES
        } else {
            1
        };
        self.write(key, n, tries, RETRY_MS)
    }
    /// `F{n}md` or `F{n}Md` depending on the model; older Intel Macs have neither.
    fn mode_key(&mut self, id: u32) -> Option<String> {
        if let Some(key) = self.mode_keys.get(&id) {
            return Some(key.clone());
        }
        for suffix in ["md", "Md"] {
            let key = format!("F{id:X}{suffix}");
            if let Some(value) = self.smc.read(&key) {
                self.templates.insert(key.clone(), value);
                self.mode_keys.insert(id, key.clone());
                return Some(key);
            }
        }
        None
    }
    fn mask(&mut self, id: u32, manual: bool) -> Result<(), AppError> {
        self.prune_pending_masks();
        // If another fan was confirmed manual via its per-fan mode key and now reads non-manual,
        // the system reclaimed it: drop any stale pending FS! bit so we do not re-enable it.
        let candidates: Vec<u32> = self
            .pending_mask_set
            .keys()
            .copied()
            .filter(|&other| other != id && self.confirmed_manual.contains(&other))
            .collect();
        for other in candidates {
            if let Some(key) = self.mode_key(other)
                && let Some(value) = self.read(&key)
                && value != 1.0
            {
                self.confirmed_manual.remove(&other);
                self.pending_mask_set.remove(&other);
            }
        }
        let observed = self.read("FS! ").ok_or_else(error)? as u32;
        let set_bits = Self::mask_bits(&self.pending_mask_set);
        let clear_bits = Self::mask_bits(&self.pending_mask_clear);
        // Overlay unconfirmed writes onto the observed mask so consecutive dual-fan updates on a
        // lagging `FS! ` readback do not overwrite each other.
        let effective = (observed | set_bits) & !clear_bits;
        let bit = 1u32.checked_shl(id).unwrap_or(0);
        let next = if manual {
            effective | bit
        } else {
            effective & !bit
        };
        self.put("FS! ", next)?;
        let now = std::time::Instant::now();
        if manual {
            self.pending_mask_set.insert(id, now);
            self.pending_mask_clear.remove(&id);
        } else {
            self.pending_mask_set.remove(&id);
            self.pending_mask_clear.insert(id, now);
        }
        // Immediately clear whichever bit is already reflected in readback.
        let _ = self.read("FS! ");
        Ok(())
    }
    /// Newer Apple firmware takes the mode key directly. Older firmware refuses it (or leaves it locked in
    /// thermalmonitord system mode 3) until the global `Ftst` unlock, then needs about three seconds before
    /// thermalmonitord lets go; without `Ftst` there is nothing else to try.
    fn unlock(&mut self, id: u32) -> Result<(), AppError> {
        let key = self.mode_key(id).ok_or_else(error)?;
        let direct_ok = self.write(&key, 1, 1, 0).is_ok();
        if direct_ok {
            let current = self.read(&key);
            if current != Some(1.0) {
                self.pending_manual.insert(id);
            } else {
                self.pending_manual.remove(&id);
                self.confirmed_manual.insert(id);
            }
            if current != Some(3.0) {
                return Ok(());
            }
        }
        match self.read("Ftst") {
            None if direct_ok => return Ok(()),
            None => return Err(error()),
            Some(state) if state != 1.0 => {
                self.write("Ftst", 1, UNLOCK_TRIES, RETRY_MS)?;
                self.pending_ftst = true;
                self.delay.wait(UNLOCK_SETTLE_MS);
                let _ = self.read("Ftst");
            }
            Some(_) => {}
        }
        self.write(&key, 1, UNLOCK_TRIES, UNLOCK_RETRY_MS)?;
        if self.read(&key) != Some(1.0) {
            self.pending_manual.insert(id);
        } else {
            self.pending_manual.remove(&id);
            self.confirmed_manual.insert(id);
        }
        Ok(())
    }
    fn confirm_non_manual(&mut self, key: &str) -> ModeCheck {
        for attempt in 0..APPLE_TRIES {
            match self.read(key) {
                Some(v) if v != 1.0 => return ModeCheck::Auto,
                None => return ModeCheck::Unreadable,
                Some(_) => {}
            }
            if attempt + 1 < APPLE_TRIES {
                self.delay.wait(RETRY_MS);
            }
        }
        ModeCheck::StillManual
    }
    /// Back to the system: confirm the mode left manual before clearing the manual target so a
    /// silently ignored write never zeroes the target while the fan stays manual. On Apple Silicon
    /// with `Ftst`, unlock `Ftst` only when the mode key is confirmed to still be manual (`1`)
    /// while `Ftst` is locked (`!= 1`), never on a mode-key read failure.
    fn automatic(&mut self, id: u32, key: &str, was_pending: bool) -> Result<(), AppError> {
        let direct_ok = self.put(key, 0).is_ok();
        if self.family != Family::Apple {
            return if direct_ok { Ok(()) } else { Err(error()) };
        }
        if direct_ok {
            if was_pending {
                // `key` was already reading non-manual before this write due to a lagging manual
                // write. Never zero `F{id}Tg` on a single stale non-manual read: if this auto
                // write was silently ignored, the delayed manual write would later land at 0 RPM.
                match self.read(key) {
                    Some(v) if v != 1.0 => return Ok(()),
                    None => return Err(error()),
                    Some(_) => {}
                }
            } else {
                match self.confirm_non_manual(key) {
                    ModeCheck::Auto => {
                        let _ = self.put(&format!("F{id:X}Tg"), 0);
                        return Ok(());
                    }
                    ModeCheck::Unreadable => return Err(error()),
                    ModeCheck::StillManual => {}
                }
            }
        } else if self.read(key) != Some(1.0) {
            return Err(error());
        }
        match self.read("Ftst") {
            Some(state) if state != 1.0 => {
                self.write("Ftst", 1, UNLOCK_TRIES, RETRY_MS)?;
                self.pending_ftst = true;
                self.delay.wait(UNLOCK_SETTLE_MS);
                let _ = self.read("Ftst");
            }
            _ => return Err(error()),
        }
        self.write(key, 0, UNLOCK_TRIES, UNLOCK_RETRY_MS)?;
        match self.confirm_non_manual(key) {
            ModeCheck::Auto => {
                let _ = self.put(&format!("F{id:X}Tg"), 0);
                Ok(())
            }
            ModeCheck::StillManual | ModeCheck::Unreadable => Err(error()),
        }
    }
    /// The global key that hands every fan to the system: FS! on Intel, `Ftst` on older Apple firmware.
    fn release(&mut self) -> Result<(), AppError> {
        self.prune_pending_masks();
        let key = if self.family == Family::Intel {
            "FS! "
        } else {
            "Ftst"
        };
        let current = self.read(key);
        let has_pending = if self.family == Family::Intel {
            !self.pending_mask_set.is_empty()
        } else {
            self.pending_ftst
        };
        // Already released, or a key this Mac doesn't have; when a read fails (or an unconfirmed
        // unlock write may still be lagging), write 0 from the cached encoding.
        if !self.templates.contains_key(key) || (!has_pending && current == Some(0.0)) {
            return Ok(());
        }
        let cleared_ids: Vec<u32> = if self.family == Family::Intel {
            let bits =
                current.map(|v| v as u32).unwrap_or(0) | Self::mask_bits(&self.pending_mask_set);
            let mut ids: std::collections::BTreeSet<u32> = self.known_ids.iter().copied().collect();
            for id in 0..16u32 {
                if (bits >> id) & 1 == 1 {
                    ids.insert(id);
                }
            }
            ids.into_iter().collect()
        } else {
            vec![]
        };
        self.put(key, 0)?;
        if self.family == Family::Apple {
            // Confirm Ftst actually returned to 0 rather than assuming a silently ignored write succeeded.
            for attempt in 0..APPLE_TRIES {
                if self.read(key) == Some(0.0) {
                    self.pending_ftst = false;
                    return Ok(());
                }
                if attempt + 1 < APPLE_TRIES {
                    self.delay.wait(RETRY_MS);
                }
            }
            return Err(error());
        }
        let now = std::time::Instant::now();
        self.pending_mask_set.clear();
        // Keep cleared bits pending until FS! readback observes them as 0, so a follow-up
        // single-fan manual write cannot re-enable other fans from a stale FS! read.
        for id in cleared_ids {
            self.pending_mask_clear.insert(id, now);
        }
        let _ = self.read(key);
        Ok(())
    }
    /// Reads every fan for helper control, requiring trustworthy mode keys (never falling back to
    /// Auto on a failed mode read) and confirming per-fan mode keys and global masks independently.
    fn read_fans_checked(&mut self) -> Result<Vec<FanState>, AppError> {
        let count = self.read("FNum").ok_or_else(error)?;
        if count.fract() != 0.0 || !(1.0..=16.0).contains(&count) {
            return Err(error());
        }
        let mask_known = self.templates.contains_key("FS! ");
        let mask = match self.family {
            Family::Intel => {
                let value = self.read("FS! ").map(|v| v as u32);
                if mask_known && value.is_none() {
                    return Err(error());
                }
                value
            }
            Family::Apple | Family::Unsupported => None,
        };
        if self.family == Family::Apple && self.pending_ftst {
            let _ = self.read("Ftst");
        }
        let mut fans = Vec::with_capacity(count as usize);
        for id in 0..count as u32 {
            let rpm = read_fan_rpm(&mut self.smc, id, "Ac").ok_or_else(error)?;
            let min_rpm = read_fan_rpm(&mut self.smc, id, "Mn").ok_or_else(error)?;
            let max_rpm = read_fan_rpm(&mut self.smc, id, "Mx").ok_or_else(error)?;
            if max_rpm == 0 || min_rpm > max_rpm {
                return Err(error());
            }
            let location = read_fan_location(&mut self.smc, id);
            let key_known = self.mode_keys.contains_key(&id);
            let mode_value = self
                .mode_key(id)
                .and_then(|key| self.read(&key))
                .filter(|n| (0.0..=30000.0).contains(n))
                .map(|n| n.round() as u32);
            let mode_missing = match self.family {
                Family::Apple => mode_value.is_none(),
                Family::Intel => {
                    (key_known && mode_value.is_none()) || (mode_value.is_none() && mask.is_none())
                }
                Family::Unsupported => true,
            };
            if mode_missing {
                return Err(error());
            }
            // Confirm `pending_manual` only from the per-fan mode key itself, never from `FS!`.
            if mode_value == Some(1) {
                self.pending_manual.remove(&id);
                if self.family == Family::Intel {
                    self.confirmed_manual.insert(id);
                }
            } else if self.family == Family::Intel
                && mode_value.is_some()
                && self.confirmed_manual.remove(&id)
                && mask.is_none_or(|m| (m >> id) & 1 == 0)
            {
                // System reclaimed a previously confirmed manual fan: drop any stale pending FS! bit.
                self.pending_mask_set.remove(&id);
            }
            let manual = mode_value == Some(1) || mask.is_some_and(|m| (m >> id) & 1 == 1);
            fans.push(FanState {
                id,
                name: location.unwrap_or_else(|| format!("Fan {}", id + 1)),
                rpm,
                min_rpm,
                max_rpm,
                target_rpm: if manual {
                    read_fan_rpm(&mut self.smc, id, "Tg")
                } else {
                    None
                },
                mode: if manual {
                    FanMode::Manual
                } else {
                    FanMode::Auto
                },
            });
        }
        self.known_ids = fans.iter().map(|f| f.id).collect();
        Ok(fans)
    }
}
impl<S: Smc, D: Delay> Hardware for SmcHardware<S, D> {
    fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
        self.read_fans_checked()
    }
    fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
        let manual = mode == FanMode::Manual;
        match self.family {
            Family::Unsupported => Err(AppError::new("E_FAN_UNSUPPORTED", "chip")),
            Family::Apple if manual => self.unlock(id),
            Family::Apple => {
                let key = self.mode_key(id).ok_or_else(error)?;
                // Skip fans already automatic (0, or thermalmonitord system mode 3) unless this fan has an
                // unconfirmed manual write whose readback may still be lagging; always write on manual (1)
                // or unreadable mode.
                let was_pending = self.pending_manual.contains(&id);
                if was_pending || matches!(self.read(&key), None | Some(1.0)) {
                    self.automatic(id, &key, was_pending)?;
                    self.pending_manual.remove(&id);
                    self.confirmed_manual.remove(&id);
                }
                // Keep the Ftst unlock while another fan is still manual (or has a pending manual write).
                if !self.pending_manual.is_empty()
                    || self.fans()?.iter().any(|f| f.mode == FanMode::Manual)
                {
                    Ok(())
                } else {
                    self.release()
                }
            }
            Family::Intel => {
                let key = self.mode_key(id);
                if let Some(key) = &key {
                    self.put(key, u32::from(manual))?;
                    if manual {
                        if self.read(key) != Some(1.0) {
                            self.pending_manual.insert(id);
                        } else {
                            self.pending_manual.remove(&id);
                            self.confirmed_manual.insert(id);
                        }
                    } else {
                        self.pending_manual.remove(&id);
                        self.confirmed_manual.remove(&id);
                    }
                }
                // If `FS! ` is known to exist on this Mac, a transient read failure must not
                // silently skip updating the bitmask.
                let mask_known = self.templates.contains_key("FS! ");
                if self.read("FS! ").is_some() || mask_known {
                    self.mask(id, manual)
                } else if key.is_some() {
                    Ok(())
                } else {
                    Err(error())
                }
            }
        }
    }
    fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
        self.put(&format!("F{id:X}Tg"), rpm)
    }
    fn reset(&mut self) -> Result<(), AppError> {
        if self.family == Family::Unsupported {
            return Err(error());
        }
        let mut failed = false;
        let mut still_manual = false;
        for id in self.known_ids.clone() {
            let Some(key) = self.mode_key(id) else {
                // Older Intel Macs keep every fan's mode in FS! alone.
                failed |= self.family == Family::Apple;
                continue;
            };
            // Skip fans already automatic (0, or Apple Silicon thermalmonitord system mode 3) unless this
            // fan has an unconfirmed manual write whose readback may still be lagging; when manual (1) or
            // unreadable, write 0 from the cached encoding.
            let was_pending = self.pending_manual.contains(&id);
            if was_pending || matches!(self.read(&key), None | Some(1.0)) {
                if self.automatic(id, &key, was_pending).is_err() {
                    failed = true;
                    if self.family == Family::Apple && self.read(&key) == Some(1.0) {
                        still_manual = true;
                    }
                } else {
                    self.pending_manual.remove(&id);
                    self.confirmed_manual.remove(&id);
                }
            }
        }
        // On Apple Silicon, never re-lock Ftst while a fan is confirmed to still be in manual mode:
        // keep it unlocked so the next retry can clear the mode key without hitting a locked SMC.
        if !(self.family == Family::Apple && still_manual) {
            if self.release().is_err() {
                failed = true;
            } else if !failed {
                self.pending_manual.clear();
                self.confirmed_manual.clear();
            }
        }
        if failed { Err(error()) } else { Ok(()) }
    }
    fn release_idle(&mut self) -> Result<(), AppError> {
        if self.family != Family::Apple || !self.pending_manual.is_empty() {
            return Ok(());
        }
        let current = self.read("Ftst");
        if !self.templates.contains_key("Ftst") || (!self.pending_ftst && current == Some(0.0)) {
            return Ok(());
        }
        if !self.fans()?.iter().any(|f| f.mode == FanMode::Manual) {
            self.release()?;
        }
        Ok(())
    }
    fn temperature(&mut self) -> Option<f64> {
        #[cfg(target_os = "macos")]
        let readings = if self.family != Family::Intel {
            super::super::sensors::apple_with_smc(&self.thermal_chip, Some(&mut self.smc))
        } else {
            super::super::sensors::intel(&mut self.smc, &self.temperature_keys)
        };
        #[cfg(not(target_os = "macos"))]
        let readings = super::super::sensors::intel(&mut self.smc, &self.temperature_keys);
        super::super::sensors::safety_temperature(&readings?)
    }
    fn serious_pressure(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            unsafe { super::bridge::on_thermal_serious() != 0 }
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
}
// Keep codecs covered independently of native hardware.
pub fn encoded(kind: [u8; 4], size: usize, rpm: u32) -> Result<Vec<u8>, AppError> {
    Value {
        kind,
        bytes: vec![0; size],
    }
    .encode(rpm)
}
