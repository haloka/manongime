use qrcode::{Color, QrCode};

/// Encoded RGBA8 bitmap for a pairing QR code (white quiet zone + crisp black modules).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingQrRgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Renders `uri` as a nearest-neighbor RGBA8 bitmap with `quiet_modules` white margin.
pub fn render_pairing_qr_rgba(
    uri: &str,
    module_px: u32,
    quiet_modules: u32,
) -> Result<PairingQrRgba, String> {
    if uri.trim().is_empty() {
        return Err("pairing URI is empty".to_owned());
    }
    let scale = module_px.clamp(1, 32);
    let quiet = quiet_modules.clamp(1, 16);
    let code = QrCode::new(uri.as_bytes()).map_err(|e| format!("QR encode failed: {e}"))?;
    let modules = u32::try_from(code.width()).map_err(|_| "QR size overflow".to_owned())?;
    let total_modules = modules.saturating_add(quiet.saturating_mul(2));
    let px_side = total_modules
        .checked_mul(scale)
        .ok_or_else(|| "QR image size overflow".to_owned())?;
    let byte_len = (px_side as usize)
        .checked_mul(px_side as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "QR byte buffer overflow".to_owned())?;

    let mut rgba = vec![255_u8; byte_len];
    for my in 0..modules {
        for mx in 0..modules {
            let is_dark = code[(mx as usize, my as usize)] == Color::Dark;
            if !is_dark {
                continue;
            }
            let x0 = (mx + quiet) * scale;
            let y0 = (my + quiet) * scale;
            for dy in 0..scale {
                let row_off = ((y0 + dy) * px_side) as usize;
                for dx in 0..scale {
                    let idx = (row_off + (x0 + dx) as usize) * 4;
                    rgba[idx] = 0x11;
                    rgba[idx + 1] = 0x13;
                    rgba[idx + 2] = 0x18;
                    rgba[idx + 3] = 0xFF;
                }
            }
        }
    }
    Ok(PairingQrRgba {
        width: px_side,
        height: px_side,
        rgba,
    })
}
