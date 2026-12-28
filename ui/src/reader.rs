use ashpd::desktop::screencast::{
    CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
    StartCastOptions,
};
use eframe::egui;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video::{self as gst_video, VideoFrameExt};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct CapturedFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub median_luma: f32,
    pub captured_at: Instant,
}

/// Fast stride-sampled median Rec. 709 sRGB luma in [0.0, 1.0] to distinguish light vs dark windows.
pub fn estimate_frame_median_luma(rgba: &[u8], width: u32, height: u32) -> f32 {
    if width == 0 || height == 0 || rgba.len() < 4 {
        return 1.0;
    }
    let w = width as usize;
    let h = height as usize;
    let step = 16usize;
    let mut samples = Vec::with_capacity((w / step + 1) * (h / step + 1));
    let mut y = 0usize;
    while y < h {
        let mut x = 0usize;
        while x < w {
            let idx = (y * w + x) * 4;
            if idx + 2 < rgba.len() {
                let luma = (0.2126 * rgba[idx] as f32
                    + 0.7152 * rgba[idx + 1] as f32
                    + 0.0722 * rgba[idx + 2] as f32)
                    / 255.0;
                samples.push(luma);
            }
            x += step;
        }
        y += step;
    }
    if samples.is_empty() {
        return 1.0;
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    samples[samples.len() / 2].clamp(0.0, 1.0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderStatus {
    Idle,
    Picking,
    Streaming { width: u32, height: u32 },
    Error(String),
}

/// Copy tightly packed RGBA rows from a potentially stride-padded video plane.
pub fn pack_rgba_tight(src: &[u8], width: u32, height: u32, stride: usize) -> Vec<u8> {
    let row_bytes = width as usize * 4;
    let total = row_bytes * height as usize;
    if stride == row_bytes && src.len() >= total {
        return src[..total].to_vec();
    }
    let mut out = vec![0u8; total];
    for y in 0..height as usize {
        let src_start = y * stride;
        let src_end = src_start + row_bytes;
        if src_end > src.len() {
            break;
        }
        let dst_start = y * row_bytes;
        out[dst_start..dst_start + row_bytes].copy_from_slice(&src[src_start..src_end]);
    }
    out
}

/// Center an aspect-ratio-preserving rectangle inside `available`.
pub fn fit_aspect_rect(available: egui::Rect, src_w: u32, src_h: u32) -> egui::Rect {
    if src_w == 0 || src_h == 0 || available.width() <= 0.0 || available.height() <= 0.0 {
        return available;
    }
    let src_aspect = src_w as f32 / src_h as f32;
    let avail_aspect = available.width() / available.height();
    let (w, h) = if src_aspect > avail_aspect {
        let w = available.width();
        (w, w / src_aspect)
    } else {
        let h = available.height();
        (h * src_aspect, h)
    };
    egui::Rect::from_center_size(available.center(), egui::vec2(w, h))
}

pub fn attach_appsink_callback(
    appsink: &gst_app::AppSink,
    latest: Arc<Mutex<Option<CapturedFrame>>>,
    status: Arc<Mutex<ReaderStatus>>,
    session_id: Arc<AtomicU64>,
    my_id: u64,
    ctx: Option<egui::Context>,
) {
    let seq = Arc::new(Mutex::new(0u64));
    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                if session_id.load(Ordering::Acquire) != my_id {
                    return Err(gst::FlowError::Eos);
                }
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                let caps = sample.caps().ok_or(gst::FlowError::Error)?;
                let info =
                    gst_video::VideoInfo::from_caps(caps).map_err(|_| gst::FlowError::Error)?;
                let vframe = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
                    .map_err(|_| gst::FlowError::Error)?;

                let width = vframe.width();
                let height = vframe.height();
                let stride = vframe.plane_stride()[0] as usize;
                let data = vframe.plane_data(0).map_err(|_| gst::FlowError::Error)?;
                let rgba = pack_rgba_tight(data, width, height, stride);
                let median_luma = estimate_frame_median_luma(&rgba, width, height);

                if session_id.load(Ordering::Acquire) != my_id {
                    return Err(gst::FlowError::Eos);
                }

                let next_seq = {
                    let mut g = seq.lock().unwrap();
                    *g += 1;
                    *g
                };

                if let Ok(mut g) = latest.lock() {
                    *g = Some(CapturedFrame {
                        seq: next_seq,
                        width,
                        height,
                        rgba,
                        median_luma,
                        captured_at: Instant::now(),
                    });
                }
                if let Ok(mut st) = status.lock() {
                    *st = ReaderStatus::Streaming { width, height };
                }
                if let Some(ref egui_ctx) = ctx {
                    egui_ctx.request_repaint();
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
}

fn finish_session_status(
    status: &Arc<Mutex<ReaderStatus>>,
    session_id: &Arc<AtomicU64>,
    my_id: u64,
    result: Result<(), String>,
) {
    if session_id.load(Ordering::Acquire) != my_id {
        return;
    }
    if let Ok(mut st) = status.lock() {
        match result {
            Err(err) => *st = ReaderStatus::Error(err),
            Ok(()) if !matches!(*st, ReaderStatus::Error(_)) => *st = ReaderStatus::Idle,
            Ok(()) => {}
        }
    }
}

pub struct WindowReader {
    status: Arc<Mutex<ReaderStatus>>,
    latest: Arc<Mutex<Option<CapturedFrame>>>,
    session_id: Arc<AtomicU64>,
    stop_tx: Option<Sender<()>>,
    last_uploaded_seq: u64,
    pub smoothed_latency_ms: f32,
}

impl Default for WindowReader {
    fn default() -> Self {
        Self {
            status: Arc::new(Mutex::new(ReaderStatus::Idle)),
            latest: Arc::new(Mutex::new(None)),
            session_id: Arc::new(AtomicU64::new(0)),
            stop_tx: None,
            last_uploaded_seq: 0,
            smoothed_latency_ms: 0.0,
        }
    }
}

impl WindowReader {
    pub fn status(&self) -> ReaderStatus {
        self.status
            .lock()
            .map(|g| g.clone())
            .unwrap_or(ReaderStatus::Idle)
    }

    pub fn start_pick(&mut self, ctx: egui::Context) {
        self.stop();
        let my_id = self.session_id.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut st) = self.status.lock() {
            *st = ReaderStatus::Picking;
        }
        let status = Arc::clone(&self.status);
        let latest = Arc::clone(&self.latest);
        let session_id = Arc::clone(&self.session_id);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        self.stop_tx = Some(stop_tx);

        thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    finish_session_status(&status, &session_id, my_id, Err(format!("tokio runtime: {e}")));
                    return;
                }
            };

            let result = rt.block_on(run_portal_capture(
                status.clone(),
                latest,
                session_id.clone(),
                my_id,
                stop_rx,
                ctx.clone(),
            ));
            finish_session_status(&status, &session_id, my_id, result);
            ctx.request_repaint();
        });
    }

    pub fn stop(&mut self) {
        self.session_id.fetch_add(1, Ordering::AcqRel);
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        self.last_uploaded_seq = 0;
        self.smoothed_latency_ms = 0.0;
        if let Ok(mut g) = self.latest.lock() {
            *g = None;
        }
        if let Ok(mut st) = self.status.lock() {
            *st = ReaderStatus::Idle;
        }
    }

    pub fn take_new_frame(&mut self) -> Option<CapturedFrame> {
        let guard = self.latest.lock().ok()?;
        let frame = guard.as_ref()?;
        if frame.seq <= self.last_uploaded_seq {
            return None;
        }
        self.last_uploaded_seq = frame.seq;
        let lat_ms = frame.captured_at.elapsed().as_secs_f32() * 1000.0;
        self.smoothed_latency_ms = if self.smoothed_latency_ms == 0.0 {
            lat_ms
        } else {
            0.2 * lat_ms + 0.8 * self.smoothed_latency_ms
        };
        Some(frame.clone())
    }
}

impl Drop for WindowReader {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn run_portal_capture(
    status: Arc<Mutex<ReaderStatus>>,
    latest: Arc<Mutex<Option<CapturedFrame>>>,
    session_id: Arc<AtomicU64>,
    my_id: u64,
    stop_rx: mpsc::Receiver<()>,
    ctx: egui::Context,
) -> Result<(), String> {
    let screencast = Screencast::new()
        .await
        .map_err(|e| format!("ScreenCast portal unavailable: {e}"))?;
    let session = screencast
        .create_session(Default::default())
        .await
        .map_err(|e| format!("create_session: {e}"))?;

    // Hard constraint: Window capture ONLY — never Monitor/Virtual (prevents recursive feedback loop).
    screencast
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_sources(SourceType::WINDOW)
                .set_multiple(false)
                .set_cursor_mode(CursorMode::EMBEDDED),
        )
        .await
        .map_err(|e| format!("select_sources: {e}"))?;

    let response = screencast
        .start(&session, None, StartCastOptions::default())
        .await
        .map_err(|e| format!("start: {e}"))?
        .response()
        .map_err(|e| format!("portal cancelled/rejected: {e}"))?;

    let stream = response
        .streams()
        .first()
        .ok_or_else(|| "no window stream returned".to_string())?;
    let node_id = stream.pipe_wire_node_id();
    let pw_fd = screencast
        .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
        .await
        .map_err(|e| format!("open_pipe_wire_remote: {e}"))?;

    gst::init().map_err(|e| format!("gstreamer init: {e}"))?;
    let pipeline = gst::Pipeline::new();
    let src = gst::ElementFactory::make("pipewiresrc")
        .property("fd", pw_fd.as_raw_fd())
        .property("path", node_id.to_string())
        .property("do-timestamp", true)
        .build()
        .map_err(|e| format!("pipewiresrc: {e}"))?;
    let convert = gst::ElementFactory::make("videoconvert")
        .build()
        .map_err(|e| format!("videoconvert: {e}"))?;
    let caps = gst_video::VideoCapsBuilder::new()
        .format(gst_video::VideoFormat::Rgba)
        .build();
    let capsfilter = gst::ElementFactory::make("capsfilter")
        .property("caps", &caps)
        .build()
        .map_err(|e| format!("capsfilter: {e}"))?;
    let appsink = gst_app::AppSink::builder()
        .caps(&caps)
        .max_buffers(1)
        .drop(true)
        .sync(false)
        .build();

    pipeline
        .add_many([&src, &convert, &capsfilter, appsink.upcast_ref()])
        .map_err(|e| format!("pipeline add_many: {e}"))?;
    gst::Element::link_many([&src, &convert, &capsfilter, appsink.upcast_ref()])
        .map_err(|e| format!("pipeline link_many: {e}"))?;

    attach_appsink_callback(&appsink, latest, status.clone(), session_id.clone(), my_id, Some(ctx));

    pipeline
        .set_state(gst::State::Playing)
        .map_err(|e| format!("pipeline Playing: {e}"))?;

    let bus = pipeline.bus();
    let mut got_eos = false;
    let mut stream_err: Option<String> = None;
    loop {
        if stop_rx.try_recv().is_ok() || session_id.load(Ordering::Acquire) != my_id {
            break;
        }
        if let Some(ref b) = bus {
            while let Some(msg) = b.pop() {
                match msg.view() {
                    gst::MessageView::Eos(_) => {
                        got_eos = true;
                        break;
                    }
                    gst::MessageView::Error(err) => {
                        stream_err = Some(format!("GStreamer error: {}", err.error()));
                        break;
                    }
                    _ => {}
                }
            }
            if got_eos || stream_err.is_some() {
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }

    // Tear down GStreamer before dropping PipeWire FD and closing portal session.
    let _ = pipeline.set_state(gst::State::Null);
    drop(pipeline);
    drop(pw_fd);
    let _ = session.close().await;

    if let Some(err) = stream_err {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_rgba_tight_handles_tight_and_padded_strides() {
        let tight = vec![10u8; 4 * 2 * 4];
        assert_eq!(pack_rgba_tight(&tight, 4, 2, 16), tight);

        let stride = 32;
        let mut padded = vec![0xAAu8; stride * 2];
        for x in 0..16 {
            padded[x] = x as u8;
            padded[stride + x] = (100 + x) as u8;
        }
        let unpacked = pack_rgba_tight(&padded, 4, 2, stride);
        assert_eq!(unpacked.len(), 32);
        assert_eq!(&unpacked[0..16], &padded[0..16]);
        assert_eq!(&unpacked[16..32], &padded[stride..stride + 16]);
    }

    #[test]
    fn fit_aspect_rect_preserves_ratio() {
        let avail = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let wide = fit_aspect_rect(avail, 1600, 800);
        assert!((wide.width() - 800.0).abs() < 1e-3);
        assert!((wide.height() - 400.0).abs() < 1e-3);

        let tall = fit_aspect_rect(avail, 400, 800);
        assert!((tall.height() - 600.0).abs() < 1e-3);
        assert!((tall.width() - 300.0).abs() < 1e-3);
    }

    #[test]
    fn gstreamer_appsink_pipeline_delivers_rgba_frames() {
        gst::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let src = gst::ElementFactory::make("videotestsrc")
            .property("num-buffers", 5i32)
            .build()
            .unwrap();
        let convert = gst::ElementFactory::make("videoconvert").build().unwrap();
        let caps = gst_video::VideoCapsBuilder::new()
            .format(gst_video::VideoFormat::Rgba)
            .width(160)
            .height(120)
            .build();
        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .unwrap();
        let appsink = gst_app::AppSink::builder()
            .caps(&caps)
            .max_buffers(1)
            .drop(true)
            .sync(false)
            .build();

        pipeline
            .add_many([&src, &convert, &capsfilter, appsink.upcast_ref()])
            .unwrap();
        gst::Element::link_many([&src, &convert, &capsfilter, appsink.upcast_ref()]).unwrap();

        let latest = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(ReaderStatus::Idle));
        let session_id = Arc::new(AtomicU64::new(1));
        attach_appsink_callback(
            &appsink,
            Arc::clone(&latest),
            Arc::clone(&status),
            Arc::clone(&session_id),
            1,
            None,
        );

        pipeline.set_state(gst::State::Playing).unwrap();
        let bus = pipeline.bus().unwrap();
        for msg in bus.iter_timed(gst::ClockTime::from_seconds(5)) {
            match msg.view() {
                gst::MessageView::Eos(_) => break,
                gst::MessageView::Error(e) => panic!("gst error: {}", e.error()),
                _ => {}
            }
        }
        pipeline.set_state(gst::State::Null).unwrap();

        let frame = latest.lock().unwrap().clone().expect("expected captured frame");
        assert_eq!(frame.width, 160);
        assert_eq!(frame.height, 120);
        assert_eq!(frame.rgba.len(), 160 * 120 * 4);
        assert!(frame.captured_at.elapsed() < Duration::from_secs(2));
        assert_eq!(
            *status.lock().unwrap(),
            ReaderStatus::Streaming {
                width: 160,
                height: 120
            }
        );
    }

    #[test]
    fn stale_session_cannot_clobber_new_session_status() {
        let status = Arc::new(Mutex::new(ReaderStatus::Picking));
        let session_id = Arc::new(AtomicU64::new(2));
        finish_session_status(&status, &session_id, 1, Ok(()));
        assert_eq!(*status.lock().unwrap(), ReaderStatus::Picking);
        finish_session_status(&status, &session_id, 1, Err("old error".to_string()));
        assert_eq!(*status.lock().unwrap(), ReaderStatus::Picking);
        finish_session_status(&status, &session_id, 2, Ok(()));
        assert_eq!(*status.lock().unwrap(), ReaderStatus::Idle);
    }

    #[test]
    fn estimate_frame_median_luma_distinguishes_dark_and_light() {
        let mut dark = vec![0u8; 64 * 64 * 4];
        for px in dark.chunks_exact_mut(4) {
            px[0] = 0x16;
            px[1] = 0x18;
            px[2] = 0x1D;
            px[3] = 255;
        }
        assert!(estimate_frame_median_luma(&dark, 64, 64) < 0.15);

        let light = vec![255u8; 64 * 64 * 4];
        assert!(estimate_frame_median_luma(&light, 64, 64) > 0.95);
    }
}
