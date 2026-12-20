//! `dsdamp-cli convert`: live DSD conversion that drops the bytes.

use dsdamp_control::DsdRate;
use std::path::Path;
use std::process::ExitCode;

pub fn convert(rate: u32, volume_db: f64, file: &Path) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let Some(rate) = DsdRate::from_multiplier(rate) else {
        eprintln!("rate {rate} is not 128, 256, 512 or 1024");
        return Ok(ExitCode::FAILURE);
    };
    let stats = dsdamp_control::convert(file, rate, volume_db)?;
    println!(
        "{rate}  {} Hz  {} ch  {} bytes  {} late chunks",
        stats.out_rate_hz, stats.channels, stats.bytes, stats.underruns
    );
    println!("The null consumer counted these bytes and dropped them. It stands in for a DAC.");
    println!("A real DAC still has to add bit order, channel mapping and the USB path.");
    println!("dsd-upsample 0.2.0 still allocates on each push. This is not a real-time DSD1024 claim.");
    Ok(ExitCode::SUCCESS)
}
