//! The error a later native-DSD open shows when a USB DAC is missing from the kernel table.
//!
//! `snd-usb-audio`'s `quirk_flags` bit 15 is `dsd_raw` (`QUIRK_FLAG_DSD_RAW`). It exposes a
//! generic raw DSD endpoint as `DSD_U32_BE`. The kernel documents the per-device form
//! `VID:PID:dsd_raw`. This text names that flag. It does not apply the flag, and it is not a
//! claim that a particular DAC was measured.

/// Names the `snd-usb-audio` `dsd_raw` flag for USB ids `vendor_id` and `product_id`.
pub fn dsd_raw_hint(vendor_id: u16, product_id: u16) -> String {
    format!(
        "USB device {vendor_id:04x}:{product_id:04x} has no native DSD format in the kernel \
         table. snd-usb-audio quirk_flags can add dsd_raw (bit 15, QUIRK_FLAG_DSD_RAW), which \
         exposes generic DSD raw as DSD_U32_BE. For example: \
         quirk_flags={vendor_id:04x}:{product_id:04x}:dsd_raw"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hint_names_the_flag_and_the_ids() {
        let text = dsd_raw_hint(0x262a, 0x1a0b);
        assert!(text.contains("quirk_flags"));
        assert!(text.contains("dsd_raw"));
        assert!(text.contains("QUIRK_FLAG_DSD_RAW"));
        assert!(text.contains("262a:1a0b"));
        assert!(text.contains("DSD_U32_BE"));
    }
}
