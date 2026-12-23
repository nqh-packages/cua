// SPDX-License-Identifier: MIT

//! The driver has no window most of the time, so macOS would treat it as unused
//! and quit it when memory runs low, in the middle of an agent's work.

const INFO_PLIST: &str = include_str!("../../../scripts/CuaDriverBundle/Contents/Info.plist");

#[test]
fn macos_may_not_quit_the_driver_to_free_memory() {
    for key in [
        "NSSupportsAutomaticTermination",
        "NSSupportsSuddenTermination",
    ] {
        let allowed = INFO_PLIST
            .split_once(&format!("<key>{key}</key>"))
            .is_some_and(|(_, value)| value.trim_start().starts_with("<true/>"));
        assert!(
            !allowed,
            "fix: set {key} to <false/> in rust/scripts/CuaDriverBundle/Contents/Info.plist"
        );
    }
}
