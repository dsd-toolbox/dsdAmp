//! Argument parsing. No extra crate: the command line is a handful of flags.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

use dsdamp_net::Packing;

use crate::{Clock, Error, ListenCfg, StreamCfg};

/// Usage text, also the suffix of a [`Error::Usage`].
pub const USAGE: &str = "\
usage: dsdamp-endpoint listen [--listen ADDR] [--capture FILE | --alsa DEVICE] [--clock immediate|sleep] [--once]
       dsdamp-endpoint send --connect ADDR --rate RATE --channels N --packing NAME --seconds S [--seed N]
       dsdamp-endpoint check --capture FILE --rate RATE --channels N --packing NAME --seconds S [--seed N]
       dsdamp-endpoint --version";

pub fn listen(mut args: impl Iterator<Item = String>) -> Result<ListenCfg, Error> {
    let mut listen = "127.0.0.1:57055".to_owned();
    let mut capture = None;
    let mut alsa = None;
    let mut clock = None;
    let mut once = false;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--listen" => listen = value(&mut args, "--listen")?,
            "--capture" => capture = Some(PathBuf::from(value(&mut args, "--capture")?)),
            "--alsa" => alsa = Some(value(&mut args, "--alsa")?),
            "--clock" => clock = Some(clock_mode(&value(&mut args, "--clock")?)?),
            "--once" => once = true,
            other => return Err(Error::Usage(format!("unknown argument {other}"))),
        }
    }
    if capture.is_some() && alsa.is_some() {
        return Err(Error::Usage("pass either --capture or --alsa".to_owned()));
    }
    if capture.is_none() && alsa.is_none() {
        return Err(Error::Usage("listen needs --capture or --alsa".to_owned()));
    }
    if alsa.is_some() && clock.is_some() {
        return Err(Error::Usage("--alsa uses the device clock and is not combined with --clock".to_owned()));
    }
    Ok(ListenCfg {
        listen: parse_addr(&listen)?,
        capture,
        alsa,
        clock: clock.unwrap_or(Clock::Immediate),
        once,
    })
}

pub struct SendCfg {
    pub connect: SocketAddr,
    pub stream: StreamCfg,
}

pub struct CheckCfg {
    pub capture: PathBuf,
    pub stream: StreamCfg,
}

pub fn send(args: impl Iterator<Item = String>) -> Result<SendCfg, Error> {
    let (connect, capture, stream) = stream_flags(args, true)?;
    let connect = connect.ok_or_else(|| Error::Usage("send needs --connect".to_owned()))?;
    if capture.is_some() {
        return Err(Error::Usage("send does not take --capture".to_owned()));
    }
    Ok(SendCfg { connect, stream })
}

pub fn check(args: impl Iterator<Item = String>) -> Result<CheckCfg, Error> {
    let (connect, capture, stream) = stream_flags(args, false)?;
    if connect.is_some() {
        return Err(Error::Usage("check does not take --connect".to_owned()));
    }
    let capture = capture.ok_or_else(|| Error::Usage("check needs --capture".to_owned()))?;
    Ok(CheckCfg { capture, stream })
}

fn stream_flags(
    mut args: impl Iterator<Item = String>,
    allow_connect: bool,
) -> Result<(Option<SocketAddr>, Option<PathBuf>, StreamCfg), Error> {
    let mut connect = None;
    let mut capture = None;
    let mut rate = None;
    let mut channels = None;
    let mut packing = None;
    let mut seconds = None;
    let mut seed = 1u64;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--connect" if allow_connect => connect = Some(parse_addr(&value(&mut args, "--connect")?)?),
            "--capture" if !allow_connect => capture = Some(PathBuf::from(value(&mut args, "--capture")?)),
            "--connect" => return Err(Error::Usage("check does not take --connect".to_owned())),
            "--capture" => return Err(Error::Usage("send does not take --capture".to_owned())),
            "--rate" => rate = Some(number(&value(&mut args, "--rate")?, "--rate")?),
            "--channels" => channels = Some(number(&value(&mut args, "--channels")?, "--channels")?),
            "--packing" => packing = Some(packing_name(&value(&mut args, "--packing")?)?),
            "--seconds" => seconds = Some(number(&value(&mut args, "--seconds")?, "--seconds")?),
            "--seed" => seed = number(&value(&mut args, "--seed")?, "--seed")?,
            other => return Err(Error::Usage(format!("unknown argument {other}"))),
        }
    }
    let rate = rate.ok_or_else(|| Error::Usage("missing --rate".to_owned()))?;
    let channels: u8 = channels.ok_or_else(|| Error::Usage("missing --channels".to_owned()))?;
    let packing = packing.ok_or_else(|| Error::Usage("missing --packing".to_owned()))?;
    let seconds = seconds.ok_or_else(|| Error::Usage("missing --seconds".to_owned()))?;
    if seconds == 0 {
        return Err(Error::Usage("--seconds must be at least 1".to_owned()));
    }
    Ok((connect, capture, StreamCfg { rate, channels, packing, seconds, seed }))
}

fn value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, Error> {
    args.next().ok_or_else(|| Error::Usage(format!("missing value for {flag}")))
}

fn parse_addr(text: &str) -> Result<SocketAddr, Error> {
    SocketAddr::from_str(text).map_err(|_| Error::Usage(format!("not an address: {text}")))
}

fn clock_mode(text: &str) -> Result<Clock, Error> {
    match text {
        "immediate" => Ok(Clock::Immediate),
        "sleep" => Ok(Clock::Sleep),
        other => Err(Error::Usage(format!("unknown clock {other}"))),
    }
}

fn packing_name(text: &str) -> Result<Packing, Error> {
    Packing::parse(text).ok_or_else(|| Error::Usage(format!("unknown packing {text}")))
}

fn number<T: FromStr>(text: &str, flag: &str) -> Result<T, Error> {
    text.parse().map_err(|_| Error::Usage(format!("{flag} is not a number")))
}
