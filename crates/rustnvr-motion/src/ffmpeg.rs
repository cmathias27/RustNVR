//! FFmpeg processes fed with fragmented MP4 built from live frames: grey
//! pictures for detection, JPEG snapshots.

use bytes::Bytes;
use rustnvr_core::{VideoFrame, VideoParams};
use rustnvr_recorder::fmp4;
use rustnvr_recorder::live_mux::{LiveMuxer, Push};
use rustnvr_stream::LiveTap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{
    AsyncBufReadExt as _, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};
use tokio::process::{Child, ChildStderr, ChildStdin, Command};
use tokio::sync::Semaphore;
use tokio::sync::broadcast::error::RecvError;

/// Snapshots taken at the same time, at most (each runs one FFmpeg).
const MAX_CONCURRENT_SNAPSHOTS: usize = 2;
/// A snapshot taking longer is abandoned.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest FFmpeg output accepted for a snapshot: a JPEG, or one raw picture
/// of a live stream (an 8K 4:2:0 picture is about 50 MB).
const MAX_SNAPSHOT_OUTPUT: usize = 64 << 20;
/// Longest header line of a raw picture stream (YUV4MPEG2), or of a frame.
const MAX_Y4M_LINE: u64 = 256;

static SNAPSHOTS: Semaphore = Semaphore::const_new(MAX_CONCURRENT_SNAPSHOTS);

/// Size of the analysed picture: `max_width` wide at most, same aspect
/// ratio, even dimensions (required by most pixel formats).
pub fn analysis_size(params: &VideoParams, max_width: u32) -> (u32, u32) {
    let even = |v: u32| (v / 2 * 2).max(2);
    let src_w = params.width.max(2);
    let w = even(max_width.min(src_w));
    let h = even(
        u32::try_from(u64::from(w) * u64::from(params.height.max(2)) / u64::from(src_w))
            .unwrap_or(2),
    );
    (w, h)
}

/// Common arguments: fragmented MP4 on standard input, its first video track.
///
/// Never `-fflags nobuffer`: FFmpeg reads the first frame (the key frame) to
/// find the stream's parameters and, with `nobuffer`, throws it away. The
/// decoder then starts on frames that refer to it: H.265 pictures came out
/// damaged until the next key frame (« Could not find ref with POC 0 »),
/// which the motion detection took for motion and graphics cards refused.
fn base_args() -> Vec<String> {
    ["-hide_banner", "-nostats", "-loglevel", "error"]
        .iter()
        .chain(&[
            "-probesize",
            "32",
            "-analyzeduration",
            "0",
            "-threads",
            "1",
            "-f",
            "mp4",
            "-i",
            "pipe:0",
            "-map",
            "0:v:0",
            "-an",
        ])
        .map(|s| (*s).to_owned())
        .collect()
}

/// Arguments decoding to `w`×`h` grey pictures, `fps` per second, on stdout.
pub fn grey_args(fps: u32, w: u32, h: u32) -> Vec<String> {
    let mut a = base_args();
    a.extend([
        "-vf".to_owned(),
        format!("fps={fps},scale={w}:{h}:flags=area,format=gray"),
        "-f".to_owned(),
        "rawvideo".to_owned(),
        "-flush_packets".to_owned(),
        "1".to_owned(),
        "pipe:1".to_owned(),
    ]);
    a
}

/// FFmpeg filters blacking out the privacy masks (`[x1, y1, x2, y2]`,
/// picture fractions), joined with commas; empty without masks. Each box is
/// rounded outwards to whole pixels: a mask never leaves a line of its edge
/// visible (the bands of a polygonal mask meet without a gap).
pub fn mask_filters(masks: &[[f32; 4]]) -> String {
    let down = |v: f32| (v.clamp(0.0, 1.0) * 10_000.0).floor() / 10_000.0;
    let up = |v: f32| (v.clamp(0.0, 1.0) * 10_000.0).ceil() / 10_000.0;
    masks
        .iter()
        .filter(|m| m[2] > m[0] && m[3] > m[1])
        .map(|&[x1, y1, x2, y2]| {
            let (x1, y1, x2, y2) = (down(x1), down(y1), up(x2), up(y2));
            format!(
                "drawbox=x=floor(iw*{x1:.4}):y=floor(ih*{y1:.4}):w=ceil(iw*{x2:.4})-floor(iw*{x1:.4}):h=ceil(ih*{y2:.4})-floor(ih*{y1:.4}):color=black:t=fill"
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Arguments decoding every picture of the fMP4 input to raw pictures
/// (YUV4MPEG2) on stdout, as they are: no filter, so the cost is the
/// decoding only. The stream header gives the real size of the pictures, the
/// pixel format and the colour range (full-range cameras stay full range).
fn raw_pictures_args() -> Vec<String> {
    let mut a = base_args();
    a.extend(["-f", "yuv4mpegpipe", "pipe:1"].map(str::to_owned));
    a
}

/// Smallest side of a zoomed picture, in pixels of the stream: about what
/// the AI models take in (416 or 640), so that a zoom never makes a picture
/// smaller than the model.
const ZOOM_MIN_SIDE: f32 = 416.0;
/// The zoom is worth it only if it enlarges the moving thing at least this
/// much over the whole picture.
const ZOOM_MIN_GAIN: f32 = 1.5;

/// A square of the `width` × `height` picture around the motion `area`
/// (fractions), for the AI to look closer: twice the size of the area,
/// at least [`ZOOM_MIN_SIDE`] pixels, kept inside the picture. `None`
/// when twice the area does not fit in the picture (large motion) or the
/// square would not enlarge the moving thing [`ZOOM_MIN_GAIN`] times (small
/// picture): the whole picture is as good then.
pub fn zoom_region(area: [f32; 4], width: u32, height: u32) -> Option<[f32; 4]> {
    let (w, h) = (width as f32, height as f32);
    if w < 1.0 || h < 1.0 {
        return None;
    }
    let [x1, y1, x2, y2] = area.map(|v| v.clamp(0.0, 1.0));
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    let wanted = ((x2 - x1) * w).max((y2 - y1) * h) * 2.0;
    if wanted > w.min(h) {
        // Large motion: the whole picture shows it well enough.
        return None;
    }
    let side = wanted.max(ZOOM_MIN_SIDE).min(w.min(h));
    if w.max(h) / side < ZOOM_MIN_GAIN {
        return None;
    }
    let (cx, cy) = ((x1 + x2) / 2.0 * w, (y1 + y2) / 2.0 * h);
    let left = (cx - side / 2.0).clamp(0.0, w - side);
    let top = (cy - side / 2.0).clamp(0.0, h - side);
    Some([left / w, top / h, (left + side) / w, (top + side) / h])
}

/// The current picture of a live stream cropped to the square of
/// [`zoom_region`] around the motion `area`, as a JPEG at most `max_width`
/// wide, `masks` blacked out first. `Ok(None)` when a zoom would not help.
/// Returns the region taken (fractions of the whole picture).
pub async fn zoomed_jpeg(
    ffmpeg: &str,
    source: &LiveTap,
    area: [f32; 4],
    max_width: u32,
    masks: &[[f32; 4]],
) -> Result<Option<(Bytes, [f32; 4])>, String> {
    let (input, width, height) = tap_input(source)?;
    let Some(region) = zoom_region(area, width, height) else {
        return Ok(None);
    };
    let jpeg = last_picture_jpeg(ffmpeg, input, max_width, masks, Some(region)).await?;
    Ok(Some((jpeg, region)))
}

/// Arguments reading one picture in `format` on stdin.
fn one_picture_input(format: &str) -> Vec<String> {
    [
        "-hide_banner",
        "-nostats",
        "-loglevel",
        "error",
        "-threads",
        "1",
        "-f",
        format,
        "-i",
        "pipe:0",
        "-frames:v",
        "1",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Arguments reading one JPEG (a photo given by the camera) on stdin and
/// writing it back at most `max_width` wide, `masks` blacked out.
fn photo_args(max_width: u32, masks: &[[f32; 4]]) -> Vec<String> {
    picture_args(one_picture_input("jpeg_pipe"), max_width, masks, None)
}

/// Arguments reading one raw picture (YUV4MPEG2, see [`raw_pictures_args`])
/// on stdin and writing it as a JPEG: `masks` blacked out, then the `crop`,
/// at most `max_width` wide.
fn raw_jpeg_args(max_width: u32, masks: &[[f32; 4]], crop: Option<[f32; 4]>) -> Vec<String> {
    picture_args(one_picture_input("yuv4mpegpipe"), max_width, masks, crop)
}

/// `input` arguments followed by the masks, the `crop` (fractions), the
/// size and the JPEG output.
///
/// JPEG needs full-range YUV, which recent FFmpeg versions no longer convert
/// implicitly.
fn picture_args(
    mut a: Vec<String>,
    max_width: u32,
    masks: &[[f32; 4]],
    crop: Option<[f32; 4]>,
) -> Vec<String> {
    let hide = mask_filters(masks);
    let hide = if hide.is_empty() {
        hide
    } else {
        format!("{hide},")
    };
    let crop = crop.map_or_else(String::new, |[x1, y1, x2, y2]| {
        format!(
            "crop=floor(iw*{:.4}):floor(ih*{:.4}):floor(iw*{x1:.4}):floor(ih*{y1:.4}),",
            x2 - x1,
            y2 - y1
        )
    });
    a.extend([
        "-vf".to_owned(),
        format!("{hide}{crop}scale='min({max_width},iw)':-2:out_range=full,format=yuvj420p"),
        "-f".to_owned(),
        "image2pipe".to_owned(),
        "-c:v".to_owned(),
        "mjpeg".to_owned(),
        "-q:v".to_owned(),
        "5".to_owned(),
        "pipe:1".to_owned(),
    ]);
    a
}

/// A running FFmpeg with its pipes.
pub struct Ffmpeg {
    /// The process (killed when dropped).
    pub child: Child,
    /// Input.
    pub stdin: ChildStdin,
    /// Output.
    pub stdout: tokio::process::ChildStdout,
    /// Last line FFmpeg wrote on stderr.
    pub last_error: Arc<Mutex<String>>,
}

impl Ffmpeg {
    /// Starts `ffmpeg` with `args`.
    pub fn spawn(ffmpeg: &str, args: &[String]) -> Result<Self, String> {
        let mut child = Command::from(rustnvr_core::child::command(ffmpeg))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("impossible de lancer FFmpeg ({ffmpeg:?}) : {e}"))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err("FFmpeg : tubes indisponibles".to_owned());
        };
        let last_error = Arc::new(Mutex::new(String::new()));
        tokio::spawn(keep_last_line(stderr, last_error.clone()));
        Ok(Self {
            child,
            stdin,
            stdout,
            last_error,
        })
    }

    /// FFmpeg's last error line, if any.
    pub fn last_error(&self) -> String {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

async fn keep_last_line(stderr: ChildStderr, last: Arc<Mutex<String>>) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::debug!(target: "ffmpeg", "{line}");
        *last.lock().unwrap_or_else(|e| e.into_inner()) = line;
    }
}

/// Why feeding stopped.
pub enum FeedEnd {
    /// The stream changed (new session or parameters) or the consumer lagged:
    /// start again from a key frame.
    Restart(&'static str),
    /// The tap was closed.
    Closed,
}

/// Writes the frames of `source` as fragmented MP4, starting with the init
/// segment of `first` (a key frame, written too), until the stream changes.
///
/// From `renew_at` on, it stops before the next key frame with
/// `Restart("renewed")`: FFmpeg's MP4 reader keeps a little state for every
/// frame it reads (about 2.7 MB per hour of video), so a long-running
/// process is replaced by a fresh one, which starts at that key frame.
pub async fn feed(
    first: VideoFrame,
    backlog: Vec<VideoFrame>,
    mut rx: tokio::sync::broadcast::Receiver<VideoFrame>,
    stdin: &mut (impl AsyncWrite + Unpin),
    renew_at: tokio::time::Instant,
) -> std::io::Result<FeedEnd> {
    stdin.write_all(&fmp4::init_segment(&first.params)).await?;
    let mut muxer = LiveMuxer::tolerant(&first);
    for f in std::iter::once(first).chain(backlog) {
        if !push(stdin, &mut muxer, f).await? {
            return Ok(FeedEnd::Restart("stream changed"));
        }
    }
    loop {
        match rx.recv().await {
            Ok(f) => {
                if f.is_key && tokio::time::Instant::now() >= renew_at {
                    return Ok(FeedEnd::Restart("renewed"));
                }
                if !push(stdin, &mut muxer, f).await? {
                    return Ok(FeedEnd::Restart("stream changed"));
                }
            }
            Err(RecvError::Lagged(_)) => return Ok(FeedEnd::Restart("detection lagging")),
            Err(RecvError::Closed) => return Ok(FeedEnd::Closed),
        }
    }
}

/// Muxes and writes one frame; false if the stream changed.
async fn push(
    stdin: &mut (impl AsyncWrite + Unpin),
    muxer: &mut LiveMuxer,
    f: VideoFrame,
) -> std::io::Result<bool> {
    match muxer.push(f) {
        Push::Nothing => Ok(true),
        Push::Fragment(b) => stdin.write_all(&b).await.map(|()| true),
        Push::Reset(reason) => {
            tracing::debug!(reason, "detection input restarts");
            Ok(false)
        }
    }
}

/// Reads exactly one `len`-byte picture; `None` at the end of the output.
pub async fn read_picture(
    stdout: &mut tokio::process::ChildStdout,
    buf: &mut [u8],
) -> std::io::Result<Option<()>> {
    match stdout.read_exact(buf).await {
        Ok(_) => Ok(Some(())),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(e),
    }
}

/// The current picture of a live stream as a JPEG, at most `max_width` wide.
///
/// Decodes the frames since the last key frame (kept by the tap) and encodes
/// the last one. Fails when the stream has no recent key frame (camera
/// offline, or group of pictures too large to be kept). The privacy `masks`
/// (picture fractions) are blacked out.
pub async fn snapshot_jpeg(
    ffmpeg: &str,
    source: &LiveTap,
    max_width: u32,
    masks: &[[f32; 4]],
) -> Result<Bytes, String> {
    let (input, _, _) = tap_input(source)?;
    last_picture_jpeg(ffmpeg, input, max_width, masks, None).await
}

/// The last picture of `input` (fMP4 from a key frame) as a JPEG.
///
/// A first FFmpeg decodes every picture to raw pictures; only the last
/// complete one is kept (choosing it by number would be fragile: the decoder
/// may drop pictures, H.265 ones following a CRA key frame that reference
/// the previous group of pictures). A second FFmpeg encodes it alone:
/// `masks` blacked out, then the `crop`, at most `max_width` wide. Encoding
/// every decoded picture as a JPEG to keep the last one made a snapshot of
/// a main stream take seconds on a small computer.
async fn last_picture_jpeg(
    ffmpeg: &str,
    input: Vec<u8>,
    max_width: u32,
    masks: &[[f32; 4]],
    crop: Option<[f32; 4]>,
) -> Result<Bytes, String> {
    let _permit = SNAPSHOTS
        .acquire()
        .await
        .map_err(|_| "captures indisponibles".to_owned())?;
    let run = async {
        let mut p = Ffmpeg::spawn(ffmpeg, &raw_pictures_args())?;
        let mut stdin = p.stdin;
        // Write while reading, so that neither pipe can fill up and block.
        let writer = tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        });
        let last = last_y4m_picture(&mut p.stdout, MAX_SNAPSHOT_OUTPUT).await;
        if last.is_err() {
            // Its output is no longer read: FFmpeg would wait for ever.
            let _ = p.child.start_kill();
        }
        let _ = writer.await;
        let status = p.child.wait().await.map_err(|e| e.to_string())?;
        let picture = match last? {
            Some(picture) => picture,
            None => {
                let detail = p
                    .last_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                return Err(format!(
                    "FFmpeg n'a pas produit d'image ({status}) {detail}"
                ));
            }
        };
        run_jpeg(ffmpeg, &raw_jpeg_args(max_width, masks, crop), picture).await
    };
    tokio::time::timeout(SNAPSHOT_TIMEOUT, run)
        .await
        .map_err(|_| "capture trop longue (délai dépassé)".to_owned())?
}

/// Bytes of one picture of a YUV4MPEG2 stream, from its `header` line
/// (`YUV4MPEG2 W… H… C…`). `None` for a header or a pixel format it does
/// not know.
fn y4m_picture_len(header: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(header).ok()?;
    let mut tokens = text.split_ascii_whitespace();
    if tokens.next()? != "YUV4MPEG2" {
        return None;
    }
    let (mut width, mut height, mut colour) = (None, None, "420jpeg");
    for t in tokens {
        if let Some(v) = t.strip_prefix('W') {
            width = v.parse::<usize>().ok();
        } else if let Some(v) = t.strip_prefix('H') {
            height = v.parse::<usize>().ok();
        } else if let Some(v) = t.strip_prefix('C') {
            colour = v;
        }
    }
    let (w, h) = (width.filter(|&w| w > 0)?, height.filter(|&h| h > 0)?);
    // Planes, and how much smaller the two colour planes are (powers of 2).
    let (planes, shift_x, shift_y, depth) = if let Some(d) = colour.strip_prefix("mono") {
        (1, 0, 0, d)
    } else if let Some(d) = colour.strip_prefix("411") {
        (3, 2, 0, d)
    } else if let Some(d) = colour.strip_prefix("420") {
        (3, 1, 1, d)
    } else if let Some(d) = colour.strip_prefix("422") {
        (3, 1, 0, d)
    } else if colour == "444alpha" {
        (4, 0, 0, "")
    } else {
        (3, 0, 0, colour.strip_prefix("444")?)
    };
    let bytes = match depth {
        "" | "jpeg" | "mpeg2" | "paldv" => 1,
        d => match d.strip_prefix('p').unwrap_or(d).parse::<u32>().ok()? {
            1..=8 => 1,
            9..=16 => 2,
            _ => return None,
        },
    };
    let luma = w.checked_mul(h)?;
    let colour_plane = w
        .div_ceil(1 << shift_x)
        .checked_mul(h.div_ceil(1 << shift_y))?;
    let samples = match planes {
        1 => luma,
        3 => luma.checked_add(colour_plane.checked_mul(2)?)?,
        _ => luma.checked_mul(4)?,
    };
    samples.checked_mul(bytes)
}

/// Reads a whole YUV4MPEG2 stream and returns its last complete picture as a
/// one-picture stream (header, `FRAME`, data), ready for FFmpeg. A picture
/// cut short at the end is ignored. `Ok(None)` without a complete picture.
/// Two pictures at most are in memory: the last complete one, and the one
/// being read.
async fn last_y4m_picture(
    output: &mut (impl tokio::io::AsyncRead + Unpin),
    max_len: usize,
) -> Result<Option<Vec<u8>>, String> {
    let mut output = BufReader::with_capacity(1 << 16, output);
    let mut header = Vec::new();
    (&mut output)
        .take(MAX_Y4M_LINE)
        .read_until(b'\n', &mut header)
        .await
        .map_err(|e| e.to_string())?;
    if header.is_empty() {
        return Ok(None);
    }
    let len = header
        .strip_suffix(b"\n")
        .and_then(y4m_picture_len)
        .ok_or_else(|| {
            let shown = String::from_utf8_lossy(&header);
            format!("images brutes illisibles ({})", shown.trim())
        })?;
    if len > max_len {
        return Err("capture trop volumineuse".to_owned());
    }
    // Every picture is stored after the same prefix, which makes it a
    // stream of its own.
    let mut prefix = header;
    prefix.extend_from_slice(b"FRAME\n");
    let start = prefix.len();
    let mut last: Option<Vec<u8>> = None;
    let mut reading: Option<Vec<u8>> = None;
    let mut line = Vec::new();
    loop {
        line.clear();
        (&mut output)
            .take(MAX_Y4M_LINE)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|e| e.to_string())?;
        if !line.starts_with(b"FRAME") || !line.ends_with(b"\n") {
            // The end, or something else than a picture: stop there.
            break;
        }
        let buf = reading.get_or_insert_with(|| {
            let mut b = prefix.clone();
            b.resize(start + len, 0);
            b
        });
        match output.read_exact(&mut buf[start..]).await {
            Ok(_) => reading = last.replace(reading.take().unwrap_or_default()),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.to_string()),
        }
    }
    // Drain what is left, so that FFmpeg ends on its own.
    let _ = tokio::io::copy(&mut output, &mut tokio::io::sink()).await;
    Ok(last)
}

/// The frames kept by `source` since its last key frame as an fMP4 input
/// for FFmpeg, with the picture width and height.
fn tap_input(source: &LiveTap) -> Result<(Vec<u8>, u32, u32), String> {
    let (frames, rx) = source.subscribe();
    drop(rx);
    let Some(first) = frames.first() else {
        return Err("aucune image récente (caméra hors ligne ?)".to_owned());
    };
    let (width, height) = (first.params.width, first.params.height);
    let mut input = fmp4::init_segment(&first.params);
    let mut muxer = LiveMuxer::tolerant(first);
    for f in frames {
        match muxer.push(f) {
            Push::Fragment(b) => input.extend_from_slice(&b),
            Push::Nothing => {}
            Push::Reset(reason) => return Err(format!("flux instable ({reason})")),
        }
    }
    if let Some(b) = muxer.finish() {
        input.extend_from_slice(&b);
    }
    Ok((input, width, height))
}

/// The first key frame kept by `source`, as an fMP4 input for FFmpeg (one
/// picture: enough to measure, much less to decode than [`snapshot_jpeg`]).
pub(crate) fn key_frame_input(source: &LiveTap) -> Result<Vec<u8>, String> {
    let (frames, rx) = source.subscribe();
    drop(rx);
    let Some(first) = frames.into_iter().next() else {
        return Err("aucune image récente (caméra hors ligne ?)".to_owned());
    };
    let mut input = fmp4::init_segment(&first.params);
    let mut muxer = LiveMuxer::tolerant(&first);
    if let Push::Fragment(b) = muxer.push(first) {
        input.extend_from_slice(&b);
    }
    if let Some(b) = muxer.finish() {
        input.extend_from_slice(&b);
    }
    Ok(input)
}

/// The first picture of `input` (fMP4) as raw `rgb24`, `width` × `height`.
pub(crate) async fn raw_picture(
    ffmpeg: &str,
    width: u32,
    height: u32,
    input: Vec<u8>,
) -> Result<Vec<u8>, String> {
    let mut args = base_args();
    args.extend([
        "-frames:v".to_owned(),
        "1".to_owned(),
        "-vf".to_owned(),
        format!("scale={width}:{height}:flags=area,format=rgb24"),
        "-f".to_owned(),
        "rawvideo".to_owned(),
        "pipe:1".to_owned(),
    ]);
    let len = (width * height * 3) as usize;
    let _permit = SNAPSHOTS
        .acquire()
        .await
        .map_err(|_| "captures indisponibles".to_owned())?;
    let run = async {
        let mut p = Ffmpeg::spawn(ffmpeg, &args)?;
        let mut stdin = p.stdin;
        let writer = tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        });
        let mut output = vec![0u8; len];
        let read = read_picture(&mut p.stdout, &mut output).await;
        let _ = writer.await;
        let _ = p.child.wait().await;
        match read {
            Ok(Some(())) => Ok(output),
            Ok(None) => {
                let detail = p
                    .last_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                Err(format!("FFmpeg n'a pas produit d'image {detail}"))
            }
            Err(e) => Err(e.to_string()),
        }
    };
    tokio::time::timeout(SNAPSHOT_TIMEOUT, run)
        .await
        .map_err(|_| "image trop longue à décoder (délai dépassé)".to_owned())?
}

/// A photo given by the camera (JPEG), at most `max_width` wide, with the
/// privacy `masks` blacked out: one picture decoded, nothing else.
pub async fn photo_jpeg(
    ffmpeg: &str,
    jpeg: Bytes,
    max_width: u32,
    masks: &[[f32; 4]],
) -> Result<Bytes, String> {
    jpeg_from(ffmpeg, &photo_args(max_width, masks), jpeg.to_vec()).await
}

/// `jpeg` with the boxes `[x1, y1, x2, y2]` (fractions of the picture)
/// drawn in blue, as the interface shows them.
pub async fn boxed_jpeg(ffmpeg: &str, jpeg: Bytes, boxes: &[[f32; 4]]) -> Result<Bytes, String> {
    if boxes.is_empty() {
        return Ok(jpeg);
    }
    jpeg_from(ffmpeg, &boxed_args(boxes), jpeg.to_vec()).await
}

/// FFmpeg arguments drawing `boxes` on a JPEG read from standard input.
fn boxed_args(boxes: &[[f32; 4]]) -> Vec<String> {
    let mut filters: Vec<String> = boxes
        .iter()
        .map(|b| {
            let [x1, y1, x2, y2] = b.map(|v| v.clamp(0.0, 1.0));
            format!(
                "drawbox=x=iw*{x1:.4}:y=ih*{y1:.4}:w=iw*{:.4}:h=ih*{:.4}:color=0x3B82F6:t=max(2\\,iw/240)",
                (x2 - x1).max(0.0),
                (y2 - y1).max(0.0)
            )
        })
        .collect();
    filters.push("format=yuvj420p".to_owned());
    [
        "-hide_banner",
        "-nostats",
        "-loglevel",
        "error",
        "-threads",
        "1",
        "-f",
        "jpeg_pipe",
        "-i",
        "pipe:0",
        "-vf",
        &filters.join(","),
        "-frames:v",
        "1",
        "-f",
        "image2pipe",
        "-c:v",
        "mjpeg",
        "-q:v",
        "3",
        "pipe:1",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Runs FFmpeg with `args` on `input` and returns the last JPEG it wrote.
async fn jpeg_from(ffmpeg: &str, args: &[String], input: Vec<u8>) -> Result<Bytes, String> {
    let _permit = SNAPSHOTS
        .acquire()
        .await
        .map_err(|_| "captures indisponibles".to_owned())?;
    tokio::time::timeout(SNAPSHOT_TIMEOUT, run_jpeg(ffmpeg, args, input))
        .await
        .map_err(|_| "capture trop longue (délai dépassé)".to_owned())?
}

/// [`jpeg_from`] without its limits (the caller holds a permit and a delay).
async fn run_jpeg(ffmpeg: &str, args: &[String], input: Vec<u8>) -> Result<Bytes, String> {
    let mut p = Ffmpeg::spawn(ffmpeg, args)?;
    let mut stdin = p.stdin;
    // Write while reading, so that neither pipe can fill up and block.
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(&input).await;
        let _ = stdin.shutdown().await;
    });
    let mut output = Vec::new();
    (&mut p.stdout)
        .take(MAX_SNAPSHOT_OUTPUT as u64 + 1)
        .read_to_end(&mut output)
        .await
        .map_err(|e| e.to_string())?;
    let _ = writer.await;
    let status = p.child.wait().await.map_err(|e| e.to_string())?;
    if output.len() > MAX_SNAPSHOT_OUTPUT {
        return Err("capture trop volumineuse".to_owned());
    }
    match last_jpeg(&output) {
        Some(jpeg) => Ok(Bytes::copy_from_slice(jpeg)),
        None => {
            let detail = p
                .last_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            Err(format!(
                "FFmpeg n'a pas produit d'image ({status}) {detail}"
            ))
        }
    }
}

/// The last complete JPEG of concatenated JPEGs. Entropy-coded data escapes
/// 0xFF bytes, so an end-of-image marker followed by a start-of-image marker
/// only occurs between pictures.
fn last_jpeg(data: &[u8]) -> Option<&[u8]> {
    if !data.ends_with(&[0xff, 0xd9]) {
        return None;
    }
    let start = data
        .windows(4)
        .rposition(|w| w == [0xff, 0xd9, 0xff, 0xd8])
        .map_or(0, |i| i + 2);
    data[start..]
        .starts_with(&[0xff, 0xd8])
        .then(|| &data[start..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustnvr_core::VideoCodec;

    fn frame(seq: u64, is_key: bool) -> VideoFrame {
        VideoFrame {
            session: 1,
            seq,
            params: Arc::new(VideoParams {
                codec: VideoCodec::H264,
                rfc6381_codec: "avc1.42C01E".into(),
                width: 320,
                height: 240,
                clock_rate: 90_000,
                sample_entry: Bytes::from_static(&[0, 0, 0, 8, b'a', b'v', b'c', b'1']),
            }),
            pts: seq as i64 * 3600,
            is_key,
            wall_time: std::time::SystemTime::now(),
            loss: 0,
            audio: None,
            data: Bytes::from(vec![0; 10]),
        }
    }

    #[tokio::test]
    async fn feeding_is_renewed_at_a_key_frame_only() {
        let (tx, rx) = tokio::sync::broadcast::channel(16);
        // Already due: the non-key frames still go through, the key frame ends it.
        for seq in 1..4 {
            tx.send(frame(seq, false)).expect("send");
        }
        tx.send(frame(4, true)).expect("send");
        let mut out = Vec::new();
        let end = feed(
            frame(0, true),
            Vec::new(),
            rx,
            &mut out,
            tokio::time::Instant::now(),
        )
        .await
        .expect("feed");
        assert!(matches!(end, FeedEnd::Restart("renewed")));
        assert!(!out.is_empty());

        // Not due: the key frame is fed and the end of the tap closes it.
        let (tx, rx) = tokio::sync::broadcast::channel(16);
        tx.send(frame(1, false)).expect("send");
        tx.send(frame(2, true)).expect("send");
        drop(tx);
        let later = tokio::time::Instant::now() + Duration::from_secs(3600);
        let end = feed(frame(0, true), Vec::new(), rx, &mut Vec::new(), later)
            .await
            .expect("feed");
        assert!(matches!(end, FeedEnd::Closed));
    }

    #[test]
    fn draws_one_box_per_object() {
        let args = boxed_args(&[[0.25, 0.5, 0.75, 1.2]]);
        let vf = &args[args.iter().position(|a| a == "-vf").expect("-vf") + 1];
        assert_eq!(
            vf,
            "drawbox=x=iw*0.2500:y=ih*0.5000:w=iw*0.5000:h=ih*0.5000:color=0x3B82F6:t=max(2\\,iw/240),format=yuvj420p"
        );
    }

    #[test]
    fn zoom_region_around_small_motion_only() {
        // A cat of 70×50 pixels in a 2304×1296 picture: a square of 416
        // pixels around it (twice its size is smaller than that).
        let area = [
            1000.0 / 2304.0,
            600.0 / 1296.0,
            1070.0 / 2304.0,
            650.0 / 1296.0,
        ];
        let [x1, y1, x2, y2] = zoom_region(area, 2304, 1296).expect("zoom");
        let px = |v: f32, n: f32| (v * n).round();
        assert_eq!(px(x2, 2304.0) - px(x1, 2304.0), 416.0);
        assert_eq!(px(y2, 1296.0) - px(y1, 1296.0), 416.0);
        // Centred on the motion.
        assert_eq!(px(x1, 2304.0), 827.0);
        assert_eq!(px(y1, 1296.0), 417.0);
        // Near a corner: shifted inside the picture.
        let corner = zoom_region([0.0, 0.0, 0.01, 0.01], 2304, 1296).expect("zoom");
        assert_eq!(corner[0], 0.0);
        assert_eq!(corner[1], 0.0);
        let far = zoom_region([0.99, 0.99, 1.0, 1.0], 2304, 1296).expect("zoom");
        assert!(
            (far[2] - 1.0).abs() < 1e-6 && (far[3] - 1.0).abs() < 1e-6,
            "{far:?}"
        );
        // Large motion, or a small picture (a sub-stream): no zoom.
        assert_eq!(zoom_region([0.2, 0.2, 0.7, 0.9], 2304, 1296), None);
        assert_eq!(zoom_region([0.4, 0.4, 0.45, 0.45], 400, 300), None);
        // An empty area.
        assert_eq!(zoom_region([0.5, 0.5, 0.5, 0.6], 2304, 1296), None);
    }

    #[test]
    fn zoom_crops_after_masks_and_before_scaling() {
        let args = picture_args(
            base_args(),
            640,
            &[[0.0, 0.0, 0.1, 0.1]],
            Some([0.25, 0.5, 0.5, 1.0]),
        );
        let vf = &args[args.iter().position(|a| a == "-vf").expect("-vf") + 1];
        assert!(vf.starts_with("drawbox="), "{vf}");
        assert!(
            vf.contains(",crop=floor(iw*0.2500):floor(ih*0.5000):floor(iw*0.2500):floor(ih*0.5000),scale='min(640,iw)'"),
            "{vf}"
        );
    }

    #[test]
    fn masks_are_filled_before_scaling() {
        assert_eq!(mask_filters(&[]), "");
        let args = raw_jpeg_args(640, &[[0.5, 0.0, 1.0, 0.25]], None);
        let vf = &args[args.iter().position(|a| a == "-vf").expect("-vf") + 1];
        assert!(
            vf.starts_with(
                "drawbox=x=floor(iw*0.5000):y=floor(ih*0.0000):w=ceil(iw*1.0000)-floor(iw*0.5000):h=ceil(ih*0.2500)-floor(ih*0.0000):color=black:t=fill,scale="
            ),
            "{vf}"
        );
    }

    /// Width and height read from the start-of-frame marker of a JPEG.
    fn jpeg_size(j: &[u8]) -> Option<(u16, u16)> {
        let mut i = 2;
        while i + 9 < j.len() {
            if j[i] != 0xff {
                return None;
            }
            let marker = j[i + 1];
            let len = usize::from(u16::from_be_bytes([j[i + 2], j[i + 3]]));
            if (0xc0..=0xc2).contains(&marker) {
                let h = u16::from_be_bytes([j[i + 5], j[i + 6]]);
                let w = u16::from_be_bytes([j[i + 7], j[i + 8]]);
                return Some((w, h));
            }
            i += 2 + len;
        }
        None
    }

    #[test]
    fn a_photo_is_read_as_a_jpeg() {
        let args = photo_args(1920, &[[0.0, 0.0, 0.5, 0.5]]);
        assert!(args.windows(2).any(|w| w == ["-f", "jpeg_pipe"]));
        let vf = &args[args.iter().position(|a| a == "-vf").expect("-vf") + 1];
        assert!(vf.contains("t=fill,scale='min(1920,iw)'"), "{vf}");
    }

    /// A real conversion: a 2560×1440 photo comes back 1920 wide, masked.
    #[tokio::test]
    async fn a_large_photo_is_reduced_and_masked() {
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=white:s=2560x1440",
                "-frames:v",
                "1",
                "-f",
                "image2pipe",
                "-c:v",
                "mjpeg",
                "pipe:1",
            ])
            .output();
        let Some(made) = made.ok().filter(|o| o.status.success()) else {
            eprintln!("ffmpeg missing: test skipped");
            return;
        };
        let photo = photo_jpeg(
            "ffmpeg",
            Bytes::from(made.stdout),
            1920,
            &[[0.0, 0.0, 0.5, 1.0]],
        )
        .await
        .expect("photo");
        assert_eq!(jpeg_size(&photo), Some((1920, 1080)));
        // A small photo keeps its size.
        let small = photo_jpeg("ffmpeg", photo.clone(), 4000, &[])
            .await
            .expect("photo");
        assert_eq!(jpeg_size(&small), Some((1920, 1080)));
        assert!(
            photo_jpeg("ffmpeg", Bytes::from_static(b"not a jpeg"), 1920, &[])
                .await
                .is_err()
        );
    }

    #[test]
    fn keeps_the_last_jpeg() {
        let one = [0xff, 0xd8, 1, 0xff, 0x00, 0xff, 0xd9];
        let two = [0xff, 0xd8, 2, 0xff, 0xd9];
        let both: Vec<u8> = one.iter().chain(&two).copied().collect();
        assert_eq!(last_jpeg(&both), Some(&two[..]));
        assert_eq!(last_jpeg(&one), Some(&one[..]));
        assert_eq!(last_jpeg(&both[..both.len() - 1]), None, "truncated");
        assert_eq!(last_jpeg(b""), None);
    }

    #[test]
    fn raw_picture_sizes_come_from_the_header() {
        let len = |h: &str| y4m_picture_len(h.as_bytes());
        // FFmpeg's header for a full-range 2560×1440 camera.
        assert_eq!(
            len("YUV4MPEG2 W2560 H1440 F15:1 Ip A1:1 C420jpeg XYSCSS=420JPEG XCOLORRANGE=FULL"),
            Some(2560 * 1440 * 3 / 2)
        );
        // Odd sizes: the colour planes are rounded up.
        assert_eq!(len("YUV4MPEG2 W3 H3 C420mpeg2"), Some(9 + 2 * 4));
        assert_eq!(
            len("YUV4MPEG2 W4 H2"),
            Some(8 + 2 * 2),
            "420jpeg by default"
        );
        assert_eq!(len("YUV4MPEG2 W4 H2 C422"), Some(8 + 2 * 4));
        assert_eq!(len("YUV4MPEG2 W4 H2 C444"), Some(24));
        assert_eq!(len("YUV4MPEG2 W4 H2 Cmono"), Some(8));
        assert_eq!(len("YUV4MPEG2 W4 H2 C420p10"), Some(2 * (8 + 2 * 2)));
        assert_eq!(len("YUV4MPEG2 W4 H2 C444alpha"), Some(32));
        assert_eq!(len("YUV4MPEG2 W4 H2 Cweird"), None);
        assert_eq!(len("YUV4MPEG2 H2 C420"), None, "no width");
        assert_eq!(len("YUV4MPEG2 W0 H2"), None);
        assert_eq!(len("RIFF W4 H2"), None);
    }

    /// A YUV4MPEG2 stream of 2×2 grey pictures (6 bytes each), one per value.
    fn y4m(values: &[u8]) -> Vec<u8> {
        let mut s = b"YUV4MPEG2 W2 H2 F10:1 Ip C420jpeg\n".to_vec();
        for &v in values {
            s.extend_from_slice(b"FRAME\n");
            s.extend_from_slice(&[v; 6]);
        }
        s
    }

    #[tokio::test]
    async fn the_last_raw_picture_is_kept() {
        let stream = y4m(&[1, 2, 3]);
        let last = last_y4m_picture(&mut &stream[..], 1 << 20)
            .await
            .expect("read")
            .expect("a picture");
        // A stream of its own with the third picture only.
        assert_eq!(last, y4m(&[3]));
        // Frame lines may carry parameters.
        let mut with_params = y4m(&[1]);
        with_params.extend_from_slice(b"FRAME Ixyz\n");
        with_params.extend_from_slice(&[9; 6]);
        let last = last_y4m_picture(&mut &with_params[..], 1 << 20)
            .await
            .expect("read");
        assert_eq!(last, Some(y4m(&[9])));
    }

    #[tokio::test]
    async fn an_incomplete_raw_picture_is_ignored() {
        let stream = y4m(&[1, 2, 3]);
        let cut = &stream[..stream.len() - 1];
        let last = last_y4m_picture(&mut &cut[..], 1 << 20)
            .await
            .expect("read");
        assert_eq!(last, Some(y4m(&[2])));
        // A lone frame line: no picture.
        let header_only = &stream[..stream.len() - 3 * 12 + 6];
        assert_eq!(
            last_y4m_picture(&mut &header_only[..], 1 << 20)
                .await
                .expect("read"),
            None
        );
        assert_eq!(
            last_y4m_picture(&mut &b""[..], 1 << 20)
                .await
                .expect("read"),
            None
        );
        // Unreadable, or too large.
        assert!(
            last_y4m_picture(&mut &b"garbage\n"[..], 1 << 20)
                .await
                .is_err()
        );
        assert_eq!(
            last_y4m_picture(&mut &stream[..], 5).await,
            Err("capture trop volumineuse".to_owned())
        );
    }

    /// Fragmented H.264 MP4 (as the live tap makes) of 20 black pictures
    /// then a dark grey one, in `pix_fmt`; `None` without FFmpeg or libx264.
    fn dark_last_picture(pix_fmt: &str) -> Option<Vec<u8>> {
        let out = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-filter_complex"])
            .arg(
                "color=c=black:s=320x240:r=10:d=2[a];color=c=0x202020:s=320x240:r=10:d=0.1[b];[a][b]concat=n=2:v=1:a=0",
            )
            .args(["-c:v", "libx264", "-g", "100", "-pix_fmt", pix_fmt])
            .args([
                "-movflags",
                "frag_every_frame+empty_moov+default_base_moof",
                "-f",
                "mp4",
                "-",
            ])
            .output()
            .ok()?;
        (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
    }

    /// `jpeg` decoded to RGB by FFmpeg.
    fn rgb(jpeg: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut child = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "jpeg_pipe", "-i", "-"])
            .args(["-pix_fmt", "rgb24", "-f", "rawvideo", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("ffmpeg runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(jpeg)
            .expect("write");
        let out = child.wait_with_output().expect("ffmpeg ends");
        assert!(out.status.success());
        out.stdout
    }

    /// A real snapshot: the last decoded picture, masked, with the colours
    /// of the camera (a full-range camera as well as a limited-range one).
    /// Skipped without FFmpeg or libx264.
    #[tokio::test]
    async fn the_snapshot_is_the_last_picture_masked_with_its_colours() {
        for pix_fmt in ["yuv420p", "yuvj420p"] {
            let Some(input) = dark_last_picture(pix_fmt) else {
                eprintln!("FFmpeg or libx264 missing: skipped");
                return;
            };
            let jpeg = last_picture_jpeg("ffmpeg", input, 320, &[[0.0, 0.0, 0.5, 1.0]], None)
                .await
                .expect("snapshot");
            assert_eq!(jpeg_size(&jpeg), Some((320, 240)));
            let px = rgb(&jpeg);
            assert_eq!(px.len(), 320 * 240 * 3);
            let at = |x: usize, y: usize| px[(y * 320 + x) * 3];
            // Right half: the last picture (0x20 = 32), not a black one, and
            // not made darker or lighter by a wrong colour range (19 or 44).
            let shown = at(240, 120);
            assert!((27..=37).contains(&shown), "{pix_fmt}: {shown}");
            // Left half: the mask (video black, 16, on a full-range picture,
            // as before raw pictures).
            assert!(at(80, 120) < 24, "{pix_fmt}: mask shows {}", at(80, 120));
        }
        // The zoom crops the same picture.
        let Some(input) = dark_last_picture("yuv420p") else {
            return;
        };
        let jpeg = last_picture_jpeg("ffmpeg", input, 640, &[], Some([0.5, 0.5, 1.0, 1.0]))
            .await
            .expect("zoom");
        assert_eq!(jpeg_size(&jpeg), Some((160, 120)));
        // Not a video: an error, not a picture.
        assert!(
            last_picture_jpeg("ffmpeg", b"not a video".to_vec(), 320, &[], None)
                .await
                .is_err()
        );
    }

    #[test]
    fn analysis_keeps_aspect_ratio_with_even_sizes() {
        let p = |w, h| VideoParams {
            codec: VideoCodec::H265,
            rfc6381_codec: String::new(),
            width: w,
            height: h,
            clock_rate: 90_000,
            sample_entry: Bytes::new(),
        };
        assert_eq!(analysis_size(&p(768, 432), 320), (320, 180));
        assert_eq!(analysis_size(&p(1920, 1080), 320), (320, 180));
        assert_eq!(analysis_size(&p(640, 480), 320), (320, 240));
        assert_eq!(analysis_size(&p(200, 101), 320), (200, 100));
        assert!(
            grey_args(5, 320, 180)
                .iter()
                .any(|a| a == "fps=5,scale=320:180:flags=area,format=gray")
        );
    }

    /// Fragmented H.265 MP4 (a key frame every 2 s) read from a pipe with
    /// the detection's arguments decodes from its first key frame: with
    /// `-fflags nobuffer`, FFmpeg threw that frame away and the first
    /// pictures came out damaged (« Could not find ref with POC 0 »), seen
    /// as motion. Skipped without FFmpeg or libx265.
    #[test]
    fn the_detection_input_keeps_the_first_key_frame() {
        let source = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=10",
            ])
            .args([
                "-t",
                "4",
                "-c:v",
                "libx265",
                "-x265-params",
                "keyint=20:min-keyint=20:log-level=error",
            ])
            .args([
                "-tag:v",
                "hvc1",
                "-movflags",
                "frag_every_frame+empty_moov+default_base_moof",
            ])
            .args(["-f", "mp4", "-"])
            .output();
        let Some(source) = source
            .ok()
            .filter(|o| o.status.success() && !o.stdout.is_empty())
        else {
            eprintln!("FFmpeg or libx265 missing: skipped");
            return;
        };
        let mut child = std::process::Command::new("ffmpeg")
            .args(grey_args(5, 320, 180))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("ffmpeg runs");
        let mut stdin = child.stdin.take().expect("stdin");
        let input = source.stdout;
        let writer = std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&input);
        });
        let out = child.wait_with_output().expect("ffmpeg ends");
        writer.join().expect("writer");
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{errors}");
        assert!(!errors.contains("Could not find ref"), "{errors}");
        assert!(errors.trim().is_empty(), "{errors}");
        assert_eq!(out.stdout.len() % (320 * 180), 0);
        assert!(
            out.stdout.len() / (320 * 180) >= 19,
            "{} pictures",
            out.stdout.len() / (320 * 180)
        );
    }

    /// A polygonal mask blacked out by FFmpeg on a white picture (skipped
    /// without FFmpeg): no pixel of the polygon stays white.
    #[test]
    fn a_polygon_mask_hides_every_pixel_of_the_polygon() {
        let mask = rustnvr_core::PrivacyMask {
            name: "toit".into(),
            rect: [0.1, 0.1, 0.9, 0.8],
            points: vec![[0.5, 0.1], [0.9, 0.5], [0.6, 0.8], [0.1, 0.6]],
        };
        let (w, h) = (320usize, 180usize);
        let out = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg(format!("color=white:size={w}x{h}"))
            .args(["-frames:v", "1", "-vf"])
            .arg(format!("{},format=gray", mask_filters(&mask.rects())))
            .args(["-f", "rawvideo", "-"])
            .output();
        let Some(out) = out.ok().filter(|o| o.status.success()) else {
            eprintln!("FFmpeg missing: skipped");
            return;
        };
        assert_eq!(out.stdout.len(), w * h);
        let mut hidden_outside = 0;
        for y in 0..h {
            for x in 0..w {
                // Four points inside the pixel: any in the polygon counts.
                let touched =
                    [(0.2, 0.2), (0.8, 0.2), (0.2, 0.8), (0.8, 0.8)]
                        .iter()
                        .any(|&(dx, dy)| {
                            mask.contains((x as f32 + dx) / w as f32, (y as f32 + dy) / h as f32)
                        });
                let value = out.stdout[y * w + x];
                if touched {
                    assert!(value < 32, "pixel ({x}, {y}) of the polygon shows: {value}");
                } else if value < 32 {
                    hidden_outside += 1;
                }
            }
        }
        // Wider than the polygon along its slanted sides, but not the box.
        let polygon_area = 0.5 * 0.7 * 0.8 * (w * h) as f64;
        assert!(
            f64::from(hidden_outside) < polygon_area * 0.25,
            "{hidden_outside} pixels hidden outside"
        );
    }
}
