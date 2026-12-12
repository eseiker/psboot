//! Where psboot keeps what it makes as it runs, in its initramfs' memory. Each is one feature's.

/// The menu was shown before, by this initramfs.
pub const AGAIN: &str = "/tmp/psboot-again";
/// An empty initramfs.
pub const NO_INITRD: &str = "/tmp/psboot-no-initrd";
pub const TYPED_INITRDS: &str = "/tmp/psboot-typed-initrds";
/// The root the menu starts on, mounted for its loader.conf.
pub const LOADER: &str = "/tmp/psboot-loader";
/// The ESP image an entry boots on through UEFI.
#[cfg(feature = "uefi")]
pub const EFI: &str = "/tmp/psboot-efi";
/// What a plugin hands over to boot: a unified kernel image's parts, several initrds as one.
#[cfg(feature = "plugins")]
pub const PLUGIN: &str = "/tmp/psboot-plugin";
#[cfg(feature = "plugins")]
pub const PLUGIN_INITRD: &str = "/tmp/psboot-plugin-initrd";
/// Where plugins mount disks.
#[cfg(feature = "plugins")]
pub const PLUGIN_MOUNTS: &str = "/run/psboot-plugins";
/// The network's entries, and an address typed in the menu: what it brought, and brings until it is whole.
#[cfg(feature = "net")]
pub const NET: &str = "/run/psboot-net";
#[cfg(feature = "net")]
pub const NET_TYPED: &str = "/run/psboot-net-typed";
#[cfg(feature = "net")]
pub const NET_TYPING: &str = "/run/psboot-net-typing";
/// A list of entries a plugin fetches.
#[cfg(feature = "net")]
pub const NET_LIST: &str = "/run/psboot-list";
/// wpa_supplicant's configuration, and the start of psboot's end of its control sockets.
#[cfg(feature = "wifi")]
pub const WIFI_CONF: &str = "/run/psboot-wifi.conf";
#[cfg(feature = "wifi")]
pub const WPA_CLIENT: &str = "/run/psboot-wpa-";
