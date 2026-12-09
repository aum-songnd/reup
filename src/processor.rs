use crate::config::VideoProcessConfig;
use anyhow::{Context, Result};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::Notify;
use tracing::{info, warn};

/// Xử lý video sau khi tải về bằng ffmpeg (xóa metadata, re-encode, đổi tốc độ,
/// crop, đóng khung nền mờ, chèn logo Page) và ghi đè lại file gốc khi thành công.
pub async fn process_video(
    cfg: &VideoProcessConfig,
    input_path: &Path,
    page_logo: Option<&Path>,
    cancel: Option<Arc<Notify>>,
) -> Result<()> {
    if !cfg.enabled {
        return Ok(());
    }

    let logo_path = resolve_logo_path(cfg, page_logo);
    let speed_changed = (cfg.speed.clamp(0.5, 2.0) - 1.0).abs() > 0.001;
    let has_crop = cfg.crop_percent.clamp(0.0, 30.0) > 0.01;
    let has_video_filters = has_crop || speed_changed || cfg.blur_frame || logo_path.is_some();

    if !cfg.strip_metadata && !cfg.reencode && !has_video_filters {
        return Ok(());
    }

    let has_audio = has_audio_stream(&cfg.ffprobe_path, input_path).await;

    let parent = input_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let temp_path = parent.join(format!("{stem}.proc.mp4"));
    let _ = tokio::fs::remove_file(&temp_path).await;

    let args = build_ffmpeg_args(
        cfg,
        input_path,
        &temp_path,
        logo_path.as_deref(),
        has_audio,
    );

    info!(
        "Đang xử lý video bằng ffmpeg ({})...",
        input_path.display()
    );

    let mut child = Command::new(&cfg.ffmpeg_path)
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Không thể chạy '{}' để xử lý video", cfg.ffmpeg_path))?;

    let stderr_handle = child.stderr.take().map(|stderr| {
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut buf = String::new();
            let mut r = stderr;
            let _ = r.read_to_string(&mut buf).await;
            buf
        })
    });

    let status = if let Some(ref notify) = cancel {
        tokio::select! {
            _ = notify.notified() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = tokio::fs::remove_file(&temp_path).await;
                anyhow::bail!("CANCELLED");
            }
            res = child.wait() => res?,
        }
    } else {
        child.wait().await?
    };

    let stderr_text = match stderr_handle {
        Some(h) => h.await.unwrap_or_default(),
        None => String::new(),
    };

    if !status.success() {
        let _ = tokio::fs::remove_file(&temp_path).await;
        let tail: String = stderr_text
            .lines()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        anyhow::bail!("ffmpeg xử lý video thất bại: {tail}");
    }

    tokio::fs::rename(&temp_path, input_path)
        .await
        .with_context(|| {
            format!(
                "Không thể thay thế file {} bằng file đã xử lý {}",
                input_path.display(),
                temp_path.display()
            )
        })?;

    info!("Đã xử lý xong video -> {}", input_path.display());
    Ok(())
}

fn resolve_logo_path(cfg: &VideoProcessConfig, page_logo: Option<&Path>) -> Option<std::path::PathBuf> {
    if let Some(p) = cfg.logo_path.as_ref() {
        let trimmed = p.to_string_lossy().trim().to_string();
        if !trimmed.is_empty() {
            let path = std::path::PathBuf::from(trimmed);
            if path.is_file() {
                return Some(path);
            }
            warn!(
                "Không tìm thấy file logo '{}', thử dùng avatar Page nếu có",
                path.display()
            );
        }
    }
    if let Some(p) = page_logo {
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

async fn has_audio_stream(ffprobe_path: &str, input_path: &Path) -> bool {
    let out = Command::new(ffprobe_path)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
        ])
        .arg(input_path)
        .output()
        .await;

    match out {
        Ok(o) if o.status.success() => !String::from_utf8_lossy(&o.stdout).trim().is_empty(),
        _ => true,
    }
}

fn build_ffmpeg_args(
    cfg: &VideoProcessConfig,
    input_path: &Path,
    output_path: &Path,
    logo_path: Option<&Path>,
    has_audio: bool,
) -> Vec<String> {
    let mut args = vec!["-y".to_string(), "-hide_banner".to_string(), "-loglevel".to_string(), "error".to_string()];
    args.push("-i".to_string());
    args.push(input_path.to_string_lossy().to_string());

    if let Some(logo) = logo_path {
        args.push("-i".to_string());
        args.push(logo.to_string_lossy().to_string());
    }

    let speed = cfg.speed.clamp(0.5, 2.0);
    let speed_changed = (speed - 1.0).abs() > 0.001;
    let crop_pct = cfg.crop_percent.clamp(0.0, 30.0);
    let has_crop = crop_pct > 0.01;
    let needs_encode = cfg.reencode || has_crop || speed_changed || cfg.blur_frame || logo_path.is_some();

    let mut v_chain = Vec::new();
    if has_crop {
        let keep = 1.0 - crop_pct / 100.0;
        v_chain.push(format!("crop=iw*{keep:.4}:ih*{keep:.4}"));
    }
    if speed_changed {
        v_chain.push(format!("setpts=PTS/{speed:.4}"));
    }
    if needs_encode && !cfg.blur_frame {
        v_chain.push("scale=trunc(iw*sar/2)*2:trunc(ih/2)*2,setsar=1".to_string());
    }

    let mut filter_parts = Vec::new();
    let mut v_cur = "0:v".to_string();

    if !v_chain.is_empty() {
        filter_parts.push(format!("[0:v]{}[v_pre]", v_chain.join(",")));
        v_cur = "v_pre".to_string();
    }

    if cfg.blur_frame {
        let fg_scale = cfg.blur_fg_scale.clamp(0.5, 0.98);
        filter_parts.push(format!(
            "[{v_cur}]split[bg][fg];[bg]gblur=sigma=20,scale=trunc(iw/2)*2:trunc(ih/2)*2[bg_s];[fg]scale=trunc(iw*{fg_scale:.4}/2)*2:-2[fg_s];[bg_s][fg_s]overlay=(W-w)/2:(H-h)/2[v_blur]"
        ));
        v_cur = "v_blur".to_string();
    }

    if logo_path.is_some() {
        let scale = cfg.logo_scale.clamp(0.03, 0.6);
        let opacity = cfg.logo_opacity.clamp(0.05, 1.0);
        let margin = cfg.logo_margin;
        let overlay_xy = match cfg.logo_position.trim().to_ascii_lowercase().as_str() {
            "top-left" => format!("{margin}:{margin}"),
            "bottom-left" => format!("{margin}:H-h-{margin}"),
            "bottom-right" => format!("W-w-{margin}:H-h-{margin}"),
            "center" => "(W-w)/2:(H-h)/2".to_string(),
            _ => format!("W-w-{margin}:{margin}"),
        };
        filter_parts.push(format!(
            "[1:v][{v_cur}]scale2ref=w=trunc(main_w*{scale:.4}/2)*2:h=-2[logo_s][v_ref];[logo_s]setsar=1,format=rgba,colorchannelmixer=aa={opacity:.2}[logo_a];[v_ref][logo_a]overlay={overlay_xy}:format=auto[v_out]"
        ));
        v_cur = "v_out".to_string();
    }

    let mut a_map = "0:a".to_string();
    if has_audio && speed_changed {
        filter_parts.push(format!("[0:a]atempo={speed:.4}[a_out]"));
        a_map = "[a_out]".to_string();
    }

    if !filter_parts.is_empty() {
        args.push("-filter_complex".to_string());
        args.push(filter_parts.join(";"));
    }

    if needs_encode {
        args.push("-map".to_string());
        args.push(if v_cur == "0:v" {
            "0:v".to_string()
        } else {
            format!("[{v_cur}]")
        });
        if has_audio {
            args.push("-map".to_string());
            args.push(a_map);
        }
    }

    if cfg.strip_metadata {
        args.push("-map_metadata".to_string());
        args.push("-1".to_string());
        args.push("-map_chapters".to_string());
        args.push("-1".to_string());
    }

    if needs_encode {
        let preset = if cfg.preset.trim().is_empty() {
            "fast"
        } else {
            cfg.preset.trim()
        };
        let crf = cfg.crf.clamp(14, 35);
        args.extend([
            "-c:v".to_string(),
            "libx264".to_string(),
            "-preset".to_string(),
            preset.to_string(),
            "-crf".to_string(),
            crf.to_string(),
            "-pix_fmt".to_string(),
            "yuv420p".to_string(),
        ]);
        if has_audio {
            args.extend([
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                "128k".to_string(),
            ]);
        }
        args.extend(["-movflags".to_string(), "+faststart".to_string()]);
    } else {
        args.extend(["-c".to_string(), "copy".to_string()]);
    }

    args.push(output_path.to_string_lossy().to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_full_filter_graph_with_logo() {
        let cfg = VideoProcessConfig {
            enabled: true,
            strip_metadata: true,
            reencode: true,
            speed: 1.04,
            crop_percent: 2.0,
            blur_frame: true,
            ..Default::default()
        };
        let args = build_ffmpeg_args(
            &cfg,
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            Some(Path::new("logo.png")),
            true,
        );
        let joined = args.join(" ");
        assert!(joined.contains("-filter_complex"));
        assert!(joined.contains("crop=iw*0.9800:ih*0.9800"));
        assert!(joined.contains("setpts=PTS/1.0400"));
        assert!(joined.contains("gblur=sigma=20"));
        assert!(joined.contains("scale2ref=w=trunc(main_w*0.1500/2)*2:h=-2"));
        assert!(joined.contains("atempo=1.0400"));
        assert!(joined.contains("-map_metadata -1"));
        assert!(joined.contains("-c:v libx264"));
    }

    #[test]
    fn builds_copy_mode_when_only_strip_metadata() {
        let cfg = VideoProcessConfig {
            enabled: true,
            strip_metadata: true,
            reencode: false,
            speed: 1.0,
            crop_percent: 0.0,
            blur_frame: false,
            ..Default::default()
        };
        let args = build_ffmpeg_args(
            &cfg,
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            None,
            false,
        );
        let joined = args.join(" ");
        assert!(!joined.contains("-filter_complex"));
        assert!(joined.contains("-map_metadata -1"));
        assert!(joined.contains("-c copy"));
    }
}
