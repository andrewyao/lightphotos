// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether the computer runs on its battery, so work nobody asked for can
//! wait. Anything unknown counts as mains power.

#[cfg(target_os = "macos")]
pub(crate) fn on_battery() -> bool {
    use objc2_core_foundation::{CFRetained, CFString, CFType};
    use std::ptr::NonNull;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> *mut CFType;
        fn IOPSGetProvidingPowerSourceType(snapshot: *const CFType) -> *const CFString;
    }

    // SAFETY: takes nothing, and returns null or an object we own.
    let Some(snapshot) = NonNull::new(unsafe { IOPSCopyPowerSourcesInfo() }) else {
        return false;
    };
    // SAFETY: the Copy call above gave us one reference, which this takes.
    let snapshot = unsafe { CFRetained::from_raw(snapshot) };
    let snapshot: &CFType = &snapshot;
    // SAFETY: `snapshot` is live. The string is null or one the snapshot or
    // the framework keeps, and is read before `snapshot` is released.
    let source = unsafe { IOPSGetProvidingPowerSourceType(snapshot).as_ref() };
    // kIOPMBatteryPowerKey from <IOKit/ps/IOPSKeys.h>.
    source.is_some_and(|s| s.to_string() == "Battery Power")
}

#[cfg(target_os = "linux")]
pub(crate) fn on_battery() -> bool {
    discharging(std::path::Path::new("/sys/class/power_supply"))
}

/// Whether a battery of the computer's own is running down and no charger
/// is connected. `supplies` has a folder for each battery and charger.
#[cfg(target_os = "linux")]
fn discharging(supplies: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(supplies) else {
        return false;
    };
    let mut running_down = false;
    for dir in entries.flatten().map(|e| e.path()) {
        let is = |file: &str, want: &str| {
            crate::paths::read_capped(&dir.join(file), 64)
                .ok()
                .flatten()
                .is_some_and(|b| b.trim_ascii() == want.as_bytes())
        };
        if is("type", "Battery") {
            // A mouse or a headset has a battery too, of scope Device.
            running_down |= !is("scope", "Device") && is("status", "Discharging");
        } else if is("online", "1") {
            return false;
        }
    }
    running_down
}

#[cfg(windows)]
pub(crate) fn on_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: the call fills the struct we own, which outlives it.
    let ok = unsafe { GetSystemPowerStatus(&mut status) };
    // 0 is offline; 255 is unknown.
    ok != 0 && status.ACLineStatus == 0
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::*;

    #[test]
    fn a_charger_or_a_mouse_battery_is_not_battery_power() {
        let dir = crate::app::test_support::temp_folder("power");
        let put = |supply: &str, file: &str, text: &str| {
            std::fs::create_dir_all(dir.join(supply)).unwrap();
            std::fs::write(dir.join(supply).join(file), text).unwrap();
        };
        put("mouse", "type", "Battery\n");
        put("mouse", "scope", "Device\n");
        put("mouse", "status", "Discharging\n");
        assert!(!discharging(&dir));
        put("BAT0", "type", "Battery\n");
        put("BAT0", "status", "Discharging\n");
        assert!(discharging(&dir));
        put("AC", "type", "Mains\n");
        put("AC", "online", "1\n");
        assert!(!discharging(&dir));
    }
}
