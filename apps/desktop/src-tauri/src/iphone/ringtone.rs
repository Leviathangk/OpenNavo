// SPDX-License-Identifier: GPL-3.0-only
//! Experimental `.m4r` ringtone builder using macOS native `/usr/bin/afconvert` (arg-array only).
//! Trims audio accurately to <= 30.0 seconds via PCM intermediate WAV before AAC encoding, and
//! preserves the generated `.m4r` locally with GarageBand fallback if direct device write fails.

use crate::{
    AppError,
    iphone::{backup::ensure_dir_chain_no_symlink, types::*},
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
};

const PCM_SAMPLE_RATE: usize = 44_100;
const PCM_CHANNELS: usize = 2;
const PCM_BYTES_PER_FRAME: usize = PCM_CHANNELS * 2; // 16-bit LE stereo = 4 bytes/frame
const PCM_BYTES_PER_SEC: usize = PCM_SAMPLE_RATE * PCM_BYTES_PER_FRAME;
const MAX_RINGTONE_SECS: f64 = 30.0;

/// Sanitize a user-supplied ringtone title into a safe filename stem.
pub fn safe_ringtone_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '\0' | '\n' | '\r'))
        .take(64)
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "OpenNavo-Ringtone".into()
    } else {
        trimmed.to_owned()
    }
}

fn open_create_new_nofollow(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// Publish a staged `.m4a` file into `output_dir` as `{stem}.m4r` (or `{stem}-2.m4r`, ...)
/// without EVER overwriting an existing file or following a symlink.
fn publish_m4r_nonclobber(
    staged: &Path,
    output_dir: &Path,
    stem: &str,
) -> Result<PathBuf, AppError> {
    for attempt in 1..=1024usize {
        let filename = if attempt == 1 {
            format!("{stem}.m4r")
        } else {
            format!("{stem}-{attempt}.m4r")
        };
        let dest = output_dir.join(&filename);
        if let Ok(meta) = fs::symlink_metadata(&dest) {
            if meta.file_type().is_symlink() {
                // Never follow or replace a symlink; pick a fresh non-colliding filename.
                continue;
            }
            continue;
        }
        match fs::hard_link(staged, &dest) {
            Ok(()) => {
                let _ = fs::remove_file(staged);
                return Ok(dest);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => match open_create_new_nofollow(&dest) {
                Ok(mut out) => {
                    let copied = (|| -> io::Result<()> {
                        let mut src = File::open(staged)?;
                        io::copy(&mut src, &mut out)?;
                        out.sync_all()?;
                        Ok(())
                    })();
                    match copied {
                        Ok(()) => {
                            let _ = fs::remove_file(staged);
                            return Ok(dest);
                        }
                        Err(e) => {
                            let _ = fs::remove_file(&dest);
                            return Err(e.into());
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            },
        }
    }
    Err(AppError::new("E_CONFLICT", "ringtone_filename_exhausted"))
}

/// Stream-truncate a 44.1 kHz 16-bit stereo RIFF/WAVE file in bounded memory (never reading a whole
/// multi-hundred-MB WAV into RAM), validating the `fmt ` chunk and rejecting empty audio.
fn trim_pcm_wav(wav_path: &Path, max_secs: f64) -> Result<f64, AppError> {
    let mut file = File::open(wav_path)?;
    let file_len = file.metadata()?.len();
    if file_len < 44 {
        return Err(AppError::new(
            "E_INVALID_ARG",
            "ringtone_wav_header_invalid",
        ));
    }
    let mut header = [0u8; 12];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Err(AppError::new(
            "E_INVALID_ARG",
            "ringtone_wav_header_invalid",
        ));
    }

    let mut pos = 12u64;
    let mut fmt_valid = false;
    let mut data_chunk: Option<(u64, u64)> = None;
    let mut chunk_hdr = [0u8; 8];
    while pos.saturating_add(8) <= file_len {
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut chunk_hdr)?;
        let id = &chunk_hdr[0..4];
        let size = u64::from(u32::from_le_bytes([
            chunk_hdr[4],
            chunk_hdr[5],
            chunk_hdr[6],
            chunk_hdr[7],
        ]));
        let payload_start = pos + 8;
        if id == b"fmt " {
            if size < 16 || payload_start.saturating_add(16) > file_len {
                return Err(AppError::new("E_INVALID_ARG", "ringtone_wav_fmt_invalid"));
            }
            let mut fmt_buf = [0u8; 16];
            file.read_exact(&mut fmt_buf)?;
            let audio_fmt = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
            let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]) as usize;
            let sample_rate =
                u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]) as usize;
            let bits_per_sample = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);
            if audio_fmt != 1
                || channels != PCM_CHANNELS
                || sample_rate != PCM_SAMPLE_RATE
                || bits_per_sample != 16
            {
                return Err(AppError::new("E_INVALID_ARG", "ringtone_wav_fmt_mismatch"));
            }
            fmt_valid = true;
        } else if id == b"data" {
            let available = file_len.saturating_sub(payload_start);
            data_chunk = Some((payload_start, size.min(available)));
        }
        if fmt_valid && data_chunk.is_some() {
            break;
        }
        let step = size.saturating_add(size % 2);
        let Some(next) = payload_start.checked_add(step) else {
            break;
        };
        pos = next;
    }

    if !fmt_valid {
        return Err(AppError::new("E_INVALID_ARG", "ringtone_wav_no_fmt_chunk"));
    }
    let (data_start, data_len) =
        data_chunk.ok_or_else(|| AppError::new("E_INVALID_ARG", "ringtone_wav_no_data_chunk"))?;

    let max_frames = (max_secs * PCM_SAMPLE_RATE as f64).round().max(1.0) as u64;
    let max_bytes = max_frames.saturating_mul(PCM_BYTES_PER_FRAME as u64);
    let kept_bytes =
        (data_len.min(max_bytes) / PCM_BYTES_PER_FRAME as u64) * PCM_BYTES_PER_FRAME as u64;
    if kept_bytes == 0 {
        return Err(AppError::new("E_INVALID_ARG", "ringtone_audio_empty"));
    }

    // Stream only the kept PCM slice (<= ~5.3 MB for 30s) into a sibling temp WAV and replace.
    let trimmed_tmp = wav_path.with_extension(format!("trim-{}.wav", uuid::Uuid::new_v4()));
    let write_res = (|| -> io::Result<()> {
        let mut out = open_create_new_nofollow(&trimmed_tmp)?;
        let riff_size = (36u64.saturating_add(kept_bytes)) as u32;
        let data_size = kept_bytes as u32;
        let mut hdr = [0u8; 44];
        hdr[0..4].copy_from_slice(b"RIFF");
        hdr[4..8].copy_from_slice(&riff_size.to_le_bytes());
        hdr[8..12].copy_from_slice(b"WAVE");
        hdr[12..16].copy_from_slice(b"fmt ");
        hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
        hdr[20..22].copy_from_slice(&1u16.to_le_bytes());
        hdr[22..24].copy_from_slice(&(PCM_CHANNELS as u16).to_le_bytes());
        hdr[24..28].copy_from_slice(&(PCM_SAMPLE_RATE as u32).to_le_bytes());
        hdr[28..32].copy_from_slice(&(PCM_BYTES_PER_SEC as u32).to_le_bytes());
        hdr[32..34].copy_from_slice(&(PCM_BYTES_PER_FRAME as u16).to_le_bytes());
        hdr[34..36].copy_from_slice(&16u16.to_le_bytes());
        hdr[36..40].copy_from_slice(b"data");
        hdr[40..44].copy_from_slice(&data_size.to_le_bytes());
        out.write_all(&hdr)?;

        file.seek(SeekFrom::Start(data_start))?;
        let mut limited = std::io::Read::by_ref(&mut file).take(kept_bytes);
        io::copy(&mut limited, &mut out)?;
        out.flush()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&trimmed_tmp);
        return Err(err.into());
    }
    fs::rename(&trimmed_tmp, wav_path)?;

    let actual_secs = (kept_bytes as f64) / (PCM_BYTES_PER_SEC as f64);
    Ok((actual_secs * 100.0).round() / 100.0)
}

/// Convert and trim an audio source file into a <= 30s AAC `.m4r` file using macOS `/usr/bin/afconvert`.
/// Never invokes a shell; rejects non-finite durations, never overwrites existing `.m4r` files or
/// follows symlinks, and fails explicitly if `afconvert` is unavailable.
pub fn build_m4r_file(
    source_audio: &Path,
    output_dir: &Path,
    name: &str,
    duration_secs: f64,
) -> Result<IphoneRingtoneBuildResult, AppError> {
    let src_meta = fs::symlink_metadata(source_audio)
        .map_err(|_| AppError::new("E_NOT_FOUND", "ringtone_source_missing"))?;
    if src_meta.file_type().is_symlink() || !src_meta.file_type().is_file() {
        return Err(AppError::new("E_INVALID_ARG", "ringtone_source_invalid"));
    }
    if !duration_secs.is_finite() {
        return Err(AppError::new("E_INVALID_ARG", "invalid_ringtone_duration"));
    }
    let afconvert = Path::new("/usr/bin/afconvert");
    if !afconvert.is_file() {
        return Err(AppError::new("E_UNSUPPORTED", "afconvert_unavailable"));
    }

    let clamped = duration_secs.clamp(1.0, MAX_RINGTONE_SECS);
    let canon_out_dir = ensure_dir_chain_no_symlink(
        output_dir,
        "ringtone_output_symlink_blocked",
        "ringtone_output_not_directory",
    )?;
    let stem = safe_ringtone_stem(name);
    let nonce = uuid::Uuid::new_v4();
    let pcm_tmp: PathBuf = canon_out_dir.join(format!(".opennavo-pcm-{nonce}.wav"));
    let m4a_tmp: PathBuf = canon_out_dir.join(format!(".opennavo-aac-{nonce}.m4a"));

    // Step 1: decode arbitrary CoreAudio-supported source to canonical 44.1kHz 16-bit stereo PCM WAV.
    let decode = Command::new(afconvert)
        .args(["-f", "WAVE", "-d", "LEI16@44100", "-c", "2"])
        .arg(source_audio)
        .arg(&pcm_tmp)
        .output()?;
    if !decode.status.success() {
        let _ = fs::remove_file(&pcm_tmp);
        return Err(AppError::new("E_UNKNOWN", "afconvert_decode_failed")
            .with_detail(String::from_utf8_lossy(&decode.stderr).trim().to_owned()));
    }

    // Step 2: sample-accurate streaming duration trim to <= clamped seconds (max 30.0s).
    let actual_secs = match trim_pcm_wav(&pcm_tmp, clamped) {
        Ok(secs) => secs,
        Err(err) => {
            let _ = fs::remove_file(&pcm_tmp);
            return Err(err);
        }
    };

    // Step 3: encode trimmed WAV to AAC .m4a and publish without clobbering or following symlinks.
    let encode = Command::new(afconvert)
        .args(["-f", "m4af", "-d", "aac", "-b", "256000"])
        .arg(&pcm_tmp)
        .arg(&m4a_tmp)
        .output();
    let _ = fs::remove_file(&pcm_tmp);

    let encode = encode?;
    if !encode.status.success() {
        let _ = fs::remove_file(&m4a_tmp);
        return Err(AppError::new("E_UNKNOWN", "afconvert_failed")
            .with_detail(String::from_utf8_lossy(&encode.stderr).trim().to_owned()));
    }
    let m4r_out = match publish_m4r_nonclobber(&m4a_tmp, &canon_out_dir, &stem) {
        Ok(p) => p,
        Err(err) => {
            let _ = fs::remove_file(&m4a_tmp);
            return Err(err);
        }
    };

    // Direct iOS ringtone injection into `/iTunes_Control/Ringtones` is experimental and varies
    // across iOS 18+ builds. Always return the preserved `.m4r` path + fallback reason clearly.
    Ok(IphoneRingtoneBuildResult {
        m4r_path: m4r_out.display().to_string(),
        name: stem,
        duration_secs: actual_secs,
        written_to_device: false,
        fallback_reason: Some("experimental_direct_write_fallback_garageband".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ringtone_stem_sanitizes_path_separators() {
        assert_eq!(safe_ringtone_stem("../../evil/tone"), "eviltone");
        assert_eq!(safe_ringtone_stem("   "), "OpenNavo-Ringtone");
        assert_eq!(safe_ringtone_stem("清晨来电"), "清晨来电");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn build_m4r_rejects_non_finite_and_trims_to_requested_duration() {
        let tmp = tempfile::tempdir().unwrap();
        let src_wav = tmp.path().join("source-5s.wav");
        // Write a valid 5-second silent 44.1kHz 16-bit stereo WAV.
        let data_len = PCM_BYTES_PER_SEC * 5;
        let mut wav = Vec::with_capacity(44 + data_len);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&(PCM_CHANNELS as u16).to_le_bytes());
        wav.extend_from_slice(&(PCM_SAMPLE_RATE as u32).to_le_bytes());
        wav.extend_from_slice(&(PCM_BYTES_PER_SEC as u32).to_le_bytes());
        wav.extend_from_slice(&(PCM_BYTES_PER_FRAME as u16).to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data_len as u32).to_le_bytes());
        wav.resize(44 + data_len, 0);
        fs::write(&src_wav, wav).unwrap();

        assert!(build_m4r_file(&src_wav, tmp.path(), "Bad", f64::NAN).is_err());
        assert!(build_m4r_file(&src_wav, tmp.path(), "Bad", f64::INFINITY).is_err());

        let res1 = build_m4r_file(&src_wav, tmp.path(), "Short Tone", 2.0).unwrap();
        assert!(Path::new(&res1.m4r_path).is_file());
        assert!((res1.duration_secs - 2.0).abs() < 0.05);

        // Second build with the same title MUST NOT overwrite the first file!
        let res2 = build_m4r_file(&src_wav, tmp.path(), "Short Tone", 2.0).unwrap();
        assert_ne!(res1.m4r_path, res2.m4r_path);
        assert!(res2.m4r_path.ends_with("Short Tone-2.m4r"));
        assert!(Path::new(&res1.m4r_path).is_file());
        assert!(Path::new(&res2.m4r_path).is_file());

        // Planted symlink at target filename must NEVER be followed or clobbered.
        let victim = tmp.path().join("victim.txt");
        fs::write(&victim, b"do-not-touch").unwrap();
        std::os::unix::fs::symlink(&victim, tmp.path().join("SymlinkTone.m4r")).unwrap();
        let res3 = build_m4r_file(&src_wav, tmp.path(), "SymlinkTone", 2.0).unwrap();
        assert!(res3.m4r_path.ends_with("SymlinkTone-2.m4r"));
        assert_eq!(fs::read(&victim).unwrap(), b"do-not-touch");
    }
}
