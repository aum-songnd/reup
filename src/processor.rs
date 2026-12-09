use crate::config::VideoProcessConfig;
use anyhow::{Context, Result};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{Notify, OnceCell};
use tracing::{info, warn};

const FFMPEG_PROCESS_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const FFPROBE_TIMEOUT: Duration = Duration::from_secs(15);
const GPU_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoEncoder {
    Nvenc,
    Qsv,
    Vaapi,
    Amf,
    Videotoolbox,
    Cpu,
}

impl VideoEncoder {
    pub fn label(self) -> &'static str {
        match self {
            VideoEncoder::Nvenc => "GPU (h264_nvenc)",
            VideoEncoder::Qsv => "GPU (h264_qsv)",
            VideoEncoder::Vaapi => "GPU (h264_vaapi)",
            VideoEncoder::Amf => "GPU (h264_amf)",
            VideoEncoder::Videotoolbox => "GPU (h264_videotoolbox)",
            VideoEncoder::Cpu => "CPU (libx264)",
        }
    }

    pub fn is_gpu(self) -> bool {
        !matches!(self, VideoEncoder::Cpu)
    }
}

static DETECTED_ENCODER: OnceCell<VideoEncoder> = OnceCell::const_new();

async fn detect_best_encoder(ffmpeg_path: &str) -> VideoEncoder {
    *DETECTED_ENCODER
        .get_or_init(|| async {
            let candidates: Vec<(VideoEncoder, Vec<&str>)> = vec![
                (
                    VideoEncoder::Nvenc,
                    vec![
                        "-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
                        "color=c=black:s=64x64:d=0.1", "-c:v", "h264_nvenc", "-f", "null", "-",
                    ],
                ),
                (
                    VideoEncoder::Qsv,
                    vec![
                        "-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
                        "color=c=black:s=64x64:d=0.1", "-c:v", "h264_qsv", "-f", "null", "-",
                    ],
                ),
                (
                    VideoEncoder::Vaapi,
                    vec![
                        "-y", "-hide_banner", "-loglevel", "error", "-vaapi_device",
                        "/dev/dri/renderD128", "-f", "lavfi", "-i",
                        "color=c=black:s=64x64:d=0.1", "-vf", "format=nv12,hwupload",
                        "-c:v", "h264_vaapi", "-f", "null", "-",
                    ],
                ),
                (
                    VideoEncoder::Amf,
                    vec![
                        "-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
                        "color=c=black:s=64x64:d=0.1", "-c:v", "h264_amf", "-f", "null", "-",
                    ],
                ),
                (
                    VideoEncoder::Videotoolbox,
                    vec![
                        "-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
                        "color=c=black:s=64x64:d=0.1", "-c:v", "h264_videotoolbox", "-f", "null",
                        "-",
                    ],
                ),
            ];

            for (enc, args) in candidates {
                if enc == VideoEncoder::Vaapi && !Path::new("/dev/dri/renderD128").exists() {
                    continue;
                }
                if enc == VideoEncoder::Videotoolbox && !cfg!(target_os = "macos") {
                    continue;
                }
                if probe_encoder(ffmpeg_path, &args).await {
                    info!("Phát hiện và tự động chọn bộ mã hóa {}", enc.label());
                    return enc;
                }
            }

            info!("Không có GPU encoder khả dụng, tự động chọn bộ mã hóa {}", VideoEncoder::Cpu.label());
            VideoEncoder::Cpu
        })
        .await
}

async fn probe_encoder(ffmpeg_path: &str, args: &[&str]) -> bool {
    let Ok(mut child) = Command::new(ffmpeg_path)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    else {
        return false;
    };

    match tokio::time::timeout(GPU_PROBE_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => status.success(),
        _ => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            false
        }
    }
}

/// Kiểm tra cấu hình có cần xử lý FFmpeg (chỉnh sửa hoặc xóa metadata) hay không.
pub fn needs_video_processing(cfg: &VideoProcessConfig, page_logo: Option<&Path>) -> bool {
    if !cfg.enabled {
        return false;
    }
    let logo_path = resolve_logo_path(cfg, page_logo);
    let speed_changed = (cfg.speed.clamp(0.5, 2.0) - 1.0).abs() > 0.001;
    let has_crop = cfg.crop_percent.clamp(0.0, 30.0) > 0.01;
    let has_video_filters = has_crop || speed_changed || cfg.blur_frame || logo_path.is_some();
    has_video_filters || cfg.strip_metadata
}

/// Kiểm tra cấu hình có cần encode (chỉnh sửa video) hay chỉ copy/bỏ qua.
pub fn needs_video_encode(cfg: &VideoProcessConfig, page_logo: Option<&Path>) -> bool {
    if !cfg.enabled {
        return false;
    }
    let logo_path = resolve_logo_path(cfg, page_logo);
    let speed_changed = (cfg.speed.clamp(0.5, 2.0) - 1.0).abs() > 0.001;
    let has_crop = cfg.crop_percent.clamp(0.0, 30.0) > 0.01;
    has_crop || speed_changed || cfg.blur_frame || logo_path.is_some()
}

/// Xử lý video từ `input_path` (chỉ đọc) sang `output_path` riêng biệt bằng ffmpeg.
pub async fn process_video_to(
    cfg: &VideoProcessConfig,
    input_path: &Path,
    output_path: &Path,
    page_logo: Option<&Path>,
    cancel: Option<Arc<Notify>>,
) -> Result<()> {
    if !cfg.enabled {
        tokio::fs::copy(input_path, output_path).await?;
        return Ok(());
    }

    let logo_path = resolve_logo_path(cfg, page_logo);
    let speed_changed = (cfg.speed.clamp(0.5, 2.0) - 1.0).abs() > 0.001;
    let has_crop = cfg.crop_percent.clamp(0.0, 30.0) > 0.01;
    let has_video_filters = has_crop || speed_changed || cfg.blur_frame || logo_path.is_some();

    if !has_video_filters && !cfg.strip_metadata {
        tokio::fs::copy(input_path, output_path).await?;
        return Ok(());
    }

    let has_audio = has_audio_stream(&cfg.ffprobe_path, input_path).await;
    if let Some(parent) = output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let temp_path = output_path.with_extension("proc.tmp.mp4");
    let _ = tokio::fs::remove_file(&temp_path).await;

    let selected_encoder = if has_video_filters {
        detect_best_encoder(&cfg.ffmpeg_path).await
    } else {
        VideoEncoder::Cpu
    };

    let gpu_sem = gpu_encode_semaphore(cfg.max_concurrent_gpu_encodes);
    let _gpu_guard = if has_video_filters && selected_encoder.is_gpu() {
        Some(gpu_sem.acquire().await.ok())
    } else {
        None
    };

    let run_res = run_ffmpeg_once(
        cfg,
        input_path,
        &temp_path,
        logo_path.as_deref(),
        has_audio,
        selected_encoder,
        cancel.as_ref(),
    )
    .await;
    drop(_gpu_guard);

    if let Err(ref err) = run_res {
        let msg = format!("{err:#}");
        if has_video_filters
            && selected_encoder.is_gpu()
            && !msg.contains("CANCELLED")
            && !msg.contains("TIMEOUT")
        {
            warn!(
                "Encode bằng {} thất bại ({msg}), tự động chuyển sang CPU (libx264)...",
                selected_encoder.label()
            );
            let _ = tokio::fs::remove_file(&temp_path).await;
            let cpu_sem = cpu_fallback_semaphore(cfg.max_concurrent_cpu_fallbacks);
            let _cpu_guard = cpu_sem.acquire().await.ok();
            run_ffmpeg_once(
                cfg,
                input_path,
                &temp_path,
                logo_path.as_deref(),
                has_audio,
                VideoEncoder::Cpu,
                cancel.as_ref(),
            )
            .await?;
        } else {
            return run_res;
        }
    }

    let temp_size = tokio::fs::metadata(&temp_path)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if temp_size < 1024 {
        let _ = tokio::fs::remove_file(&temp_path).await;
        anyhow::bail!("File đầu ra FFmpeg quá nhỏ hoặc trống ({temp_size} bytes)");
    }

    tokio::fs::rename(&temp_path, output_path)
        .await
        .with_context(|| {
            format!(
                "Không thể lưu file đã xử lý {} -> {}",
                temp_path.display(),
                output_path.display()
            )
        })?;

    info!("Đã xử lý xong video -> {}", output_path.display());
    Ok(())
}

/// Xử lý video sau khi tải về bằng ffmpeg:
/// - Không chỉnh sửa video -> bỏ qua encode (chỉ copy nếu cần xóa metadata).
/// - Có chỉnh sửa & GPU hỗ trợ -> encode bằng GPU.
/// - Có chỉnh sửa & không có GPU -> encode bằng CPU (`libx264`).
#[allow(dead_code)]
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

    // Không chỉnh sửa video -> bỏ qua encode; chỉ chạy ffmpeg copy nếu cần strip_metadata.
    if !has_video_filters && !cfg.strip_metadata {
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

    let selected_encoder = if has_video_filters {
        detect_best_encoder(&cfg.ffmpeg_path).await
    } else {
        VideoEncoder::Cpu
    };

    let run_res = run_ffmpeg_once(
        cfg,
        input_path,
        &temp_path,
        logo_path.as_deref(),
        has_audio,
        selected_encoder,
        cancel.as_ref(),
    )
    .await;

    // Nếu GPU encode thất bại do driver/filter không tương thích, tự động fallback về CPU.
    if let Err(ref err) = run_res {
        let msg = format!("{err:#}");
        if has_video_filters
            && selected_encoder.is_gpu()
            && !msg.contains("CANCELLED")
            && !msg.contains("TIMEOUT")
        {
            warn!(
                "Encode bằng {} thất bại ({msg}), tự động chuyển sang CPU (libx264)...",
                selected_encoder.label()
            );
            let _ = tokio::fs::remove_file(&temp_path).await;
            run_ffmpeg_once(
                cfg,
                input_path,
                &temp_path,
                logo_path.as_deref(),
                has_audio,
                VideoEncoder::Cpu,
                cancel.as_ref(),
            )
            .await?;
        } else {
            return run_res;
        }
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

async fn run_ffmpeg_once(
    cfg: &VideoProcessConfig,
    input_path: &Path,
    temp_path: &Path,
    logo_path: Option<&Path>,
    has_audio: bool,
    encoder: VideoEncoder,
    cancel: Option<&Arc<Notify>>,
) -> Result<()> {
    let args = build_ffmpeg_args(cfg, input_path, temp_path, logo_path, has_audio, encoder);

    info!(
        "Đang xử lý video bằng ffmpeg [{}] ({})...",
        if args.iter().any(|a| a == "copy") {
            "Copy (không encode)".to_string()
        } else {
            encoder.label().to_string()
        },
        input_path.display()
    );

    let mut cmd = Command::new(&cfg.ffmpeg_path);
    crate::cache::configure_isolated_process_group(&mut cmd);
    let mut child = cmd
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("Không thể chạy '{}' để xử lý video", cfg.ffmpeg_path))?;

    let stderr_handle = child.stderr.take().map(|stderr| {
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            const MAX_STDERR_BYTES: usize = 64 * 1024;
            let mut buf = Vec::with_capacity(4096);
            let mut tmp = [0u8; 4096];
            let mut r = stderr;
            while let Ok(n) = r.read(&mut tmp).await {
                if n == 0 {
                    break;
                }
                if buf.len() + n > MAX_STDERR_BYTES {
                    let drop_bytes = (buf.len() + n) - MAX_STDERR_BYTES;
                    if drop_bytes >= buf.len() {
                        buf.clear();
                    } else {
                        buf.drain(..drop_bytes);
                    }
                }
                let take = n.min(MAX_STDERR_BYTES);
                buf.extend_from_slice(&tmp[n - take..n]);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    });

    let wait_fut = async {
        if let Some(notify) = cancel {
            tokio::select! {
                _ = notify.notified() => {
                    crate::cache::kill_child_tree(&mut child).await;
                    let _ = tokio::fs::remove_file(temp_path).await;
                    anyhow::bail!("CANCELLED");
                }
                res = child.wait() => res.map_err(anyhow::Error::from),
            }
        } else {
            child.wait().await.map_err(anyhow::Error::from)
        }
    };

    let status = match tokio::time::timeout(FFMPEG_PROCESS_TIMEOUT, wait_fut).await {
        Ok(res) => res?,
        Err(_) => {
            crate::cache::kill_child_tree(&mut child).await;
            if let Some(h) = stderr_handle {
                h.abort();
            }
            let _ = tokio::fs::remove_file(temp_path).await;
            anyhow::bail!(
                "TIMEOUT: ffmpeg xử lý video vượt quá {} phút",
                FFMPEG_PROCESS_TIMEOUT.as_secs() / 60
            );
        }
    };

    let stderr_text = match stderr_handle {
        Some(h) => h.await.unwrap_or_default(),
        None => String::new(),
    };

    if !status.success() {
        let _ = tokio::fs::remove_file(temp_path).await;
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

    Ok(())
}

pub fn resolve_logo_path(cfg: &VideoProcessConfig, page_logo: Option<&Path>) -> Option<std::path::PathBuf> {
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

fn gpu_encode_semaphore(limit: usize) -> &'static tokio::sync::Semaphore {
    static SEM: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    SEM.get_or_init(|| tokio::sync::Semaphore::new(limit.max(1)))
}

fn cpu_fallback_semaphore(limit: usize) -> &'static tokio::sync::Semaphore {
    static SEM: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    SEM.get_or_init(|| tokio::sync::Semaphore::new(limit.max(1)))
}

async fn has_audio_stream(ffprobe_path: &str, input_path: &Path) -> bool {
    static AUDIO_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (u64, bool)>>> =
        std::sync::OnceLock::new();
    let cache = AUDIO_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let key = input_path.to_string_lossy().to_string();
    let size = tokio::fs::metadata(input_path).await.map(|m| m.len()).unwrap_or(0);
    if size > 0 {
        if let Some((cached_size, has)) = cache.lock().unwrap().get(&key).copied() {
            if cached_size == size {
                return has;
            }
        }
    }

    let mut cmd = Command::new(ffprobe_path);
    cmd.args([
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
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);

    let Ok(child) = cmd.spawn() else {
        return true;
    };

    let result = match tokio::time::timeout(FFPROBE_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(o)) if o.status.success() => !String::from_utf8_lossy(&o.stdout).trim().is_empty(),
        _ => return true,
    };

    if size > 0 {
        let mut map = cache.lock().unwrap();
        if map.len() > 2000 {
            map.clear();
        }
        map.insert(key, (size, result));
    }
    result
}

fn build_ffmpeg_args(
    cfg: &VideoProcessConfig,
    input_path: &Path,
    output_path: &Path,
    logo_path: Option<&Path>,
    has_audio: bool,
    encoder: VideoEncoder,
) -> Vec<String> {
    let mut args = vec![
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
    ];

    let speed = cfg.speed.clamp(0.5, 2.0);
    let speed_changed = (speed - 1.0).abs() > 0.001;
    let crop_pct = cfg.crop_percent.clamp(0.0, 30.0);
    let has_crop = crop_pct > 0.01;
    let needs_encode = has_crop || speed_changed || cfg.blur_frame || logo_path.is_some();

    if needs_encode && encoder == VideoEncoder::Vaapi {
        args.extend(["-vaapi_device".to_string(), "/dev/dri/renderD128".to_string()]);
    }

    args.push("-i".to_string());
    args.push(input_path.to_string_lossy().to_string());

    if let Some(logo) = logo_path {
        args.push("-i".to_string());
        args.push(logo.to_string_lossy().to_string());
    }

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

    if needs_encode && encoder == VideoEncoder::Vaapi {
        filter_parts.push(format!("[{v_cur}]format=nv12,hwupload[v_hw]"));
        v_cur = "v_hw".to_string();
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
        if cfg.max_fps > 0 {
            args.extend(["-fpsmax".to_string(), cfg.max_fps.to_string()]);
        }
        let preset = if cfg.preset.trim().is_empty() {
            "fast"
        } else {
            cfg.preset.trim()
        };
        let crf = cfg.crf.clamp(14, 35);
        match encoder {
            VideoEncoder::Nvenc => {
                args.extend([
                    "-c:v".to_string(),
                    "h264_nvenc".to_string(),
                    "-preset".to_string(),
                    "p4".to_string(),
                    "-rc".to_string(),
                    "vbr".to_string(),
                    "-cq".to_string(),
                    crf.to_string(),
                    "-pix_fmt".to_string(),
                    "yuv420p".to_string(),
                ]);
            }
            VideoEncoder::Qsv => {
                args.extend([
                    "-c:v".to_string(),
                    "h264_qsv".to_string(),
                    "-global_quality".to_string(),
                    crf.to_string(),
                    "-pix_fmt".to_string(),
                    "nv12".to_string(),
                ]);
            }
            VideoEncoder::Vaapi => {
                args.extend([
                    "-c:v".to_string(),
                    "h264_vaapi".to_string(),
                    "-qp".to_string(),
                    crf.to_string(),
                ]);
            }
            VideoEncoder::Amf => {
                args.extend([
                    "-c:v".to_string(),
                    "h264_amf".to_string(),
                    "-quality".to_string(),
                    "balanced".to_string(),
                    "-rc".to_string(),
                    "cqp".to_string(),
                    "-qp_i".to_string(),
                    crf.to_string(),
                    "-qp_p".to_string(),
                    crf.to_string(),
                ]);
            }
            VideoEncoder::Videotoolbox => {
                args.extend([
                    "-c:v".to_string(),
                    "h264_videotoolbox".to_string(),
                    "-q:v".to_string(),
                    "65".to_string(),
                ]);
            }
            VideoEncoder::Cpu => {
                let threads = if cfg.ffmpeg_threads > 0 {
                    cfg.ffmpeg_threads
                } else {
                    std::thread::available_parallelism()
                        .map(|n| (n.get() / 2).clamp(2, 4))
                        .unwrap_or(2)
                };
                args.extend([
                    "-c:v".to_string(),
                    "libx264".to_string(),
                    "-threads".to_string(),
                    threads.to_string(),
                    "-preset".to_string(),
                    preset.to_string(),
                    "-crf".to_string(),
                    crf.to_string(),
                    "-pix_fmt".to_string(),
                    "yuv420p".to_string(),
                ]);
            }
        }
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
    fn builds_full_filter_graph_with_logo_cpu() {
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
            VideoEncoder::Cpu,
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
    fn builds_gpu_nvenc_args_when_edits_present() {
        let cfg = VideoProcessConfig {
            enabled: true,
            strip_metadata: false,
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
            Some(Path::new("logo.png")),
            true,
            VideoEncoder::Nvenc,
        );
        let joined = args.join(" ");
        assert!(joined.contains("-c:v h264_nvenc"));
    }

    #[test]
    fn skips_encode_when_no_video_edits() {
        let cfg = VideoProcessConfig {
            enabled: true,
            strip_metadata: true,
            reencode: true,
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
            VideoEncoder::Nvenc,
        );
        let joined = args.join(" ");
        assert!(!joined.contains("-filter_complex"));
        assert!(joined.contains("-map_metadata -1"));
        assert!(joined.contains("-c copy"));
    }
}
