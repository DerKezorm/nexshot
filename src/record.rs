//! Writing a PipeWire video stream to an MP4 file with the `gst-launch-1.0`
//! program, so nexshot itself links no media libraries.
//!
//! The encoder is the first that is installed of: VA-API (hardware), x264,
//! OpenH264. MP4 comes straight from GStreamer's `mp4mux` if it is installed;
//! otherwise GStreamer writes MPEG-TS and ffmpeg repacks it into MP4 without
//! encoding again.
//!
//! Sound, when asked for, comes from PipeWire as well: the monitor of the
//! default output (what the computer plays) and the default microphone, mixed
//! into one AAC track. Without an AAC encoder recordings stay silent.

use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use smithay_client_toolkit::reexports::calloop::channel::Sender;

use crate::ipc::Msg;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mux {
    Mp4,
    /// MPEG-TS from GStreamer, then `ffmpeg -c copy` into MP4.
    TsThenFfmpeg,
}

#[derive(Clone, Debug)]
pub struct Plan {
    encoder: &'static str,
    mux: Mux,
    /// The AAC encoder, if sound can be recorded.
    audio: Option<&'static str>,
}

/// Where the frames come from: a PipeWire node, on the PipeWire remote the
/// portal opened (or the default one), with the area cut out if the stream
/// shows more than it.
#[derive(Clone, Debug)]
pub struct Source {
    pub node: u32,
    pub fd: Option<Arc<OwnedFd>>,
    pub crop: Option<Crop>,
}

impl Source {
    pub fn node(node: u32) -> Self {
        Source { node, fd: None, crop: None }
    }

    /// The pipewiresrc element and, if needed, the cut: the start of a pipeline.
    fn element(&self, props: &str) -> String {
        let fd = self.fd.as_ref().map(|f| format!("fd={} ", f.as_raw_fd())).unwrap_or_default();
        let mut desc = format!("pipewiresrc {fd}path={} {props}", self.node);
        if let Some(c) = self.crop {
            // Brought to the screen's size first: a portal may send another.
            desc.push_str(&format!(
                " ! videoconvert ! videoscale ! video/x-raw,width={},height={} \
                 ! videocrop left={} top={} right={} bottom={}",
                c.full.0, c.full.1, c.left, c.top, c.right, c.bottom
            ));
        }
        desc
    }

    /// Lets the child process inherit the portal's PipeWire remote.
    fn hand_to(&self, cmd: &mut Command) {
        if let Some(fd) = &self.fd {
            let raw = fd.as_raw_fd();
            // SAFETY: only fcntl, which is async-signal-safe, runs in the child.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::fcntl(raw, libc::F_SETFD, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
}

/// The area within a whole screen, in the screen's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crop {
    pub full: (u32, u32),
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// Which sound goes into a video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sound {
    /// What the computer plays.
    pub system: bool,
    pub mic: bool,
}

impl Sound {
    fn any(self) -> bool {
        self.system || self.mic
    }
}

pub fn has_element(name: &str) -> bool {
    Command::new("gst-inspect-1.0")
        // Without a version, GStreamer before 1.24 wants the plugin at least
        // as new as itself, and the PipeWire plugin counts its own (0.3.x).
        .args(["--exists", "--atleast-version=0.0.0", name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn has_program(name: &str) -> bool {
    Command::new(name).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

/// The H.264 encoders in the order nexshot prefers them, with the elements each
/// needs. Every one is fed NV12 frames.
const ENCODERS: &[(&[&str], &str)] = &[
    // VA-API gets its frames through vapostproc: fed system memory directly,
    // vah264enc misplaces the colour plane at many sizes.
    (
        &["vah264enc", "vapostproc"],
        "vapostproc ! video/x-raw(memory:VAMemory),format=NV12 ! vah264enc rate-control=cqp qpi=22 qpp=24 qpb=26 key-int-max=120",
    ),
    (&["x264enc"], "x264enc pass=quant quantizer=21 speed-preset=veryfast tune=zerolatency key-int-max=120"),
    // OpenH264 (Fedora, openSUSE) takes I420 only.
    (&["openh264enc"], "videoconvert ! video/x-raw,format=I420 ! openh264enc complexity=low bitrate=12000000"),
];

/// The AAC encoder for sound in videos, if there is one.
pub fn aac_encoder() -> Option<&'static str> {
    if !(has_element("audiomixer") && has_element("audioconvert") && has_element("audioresample")) {
        return None;
    }
    ["fdkaacenc", "avenc_aac", "voaacenc"].into_iter().find(|e| has_element(e))
}

/// Whether an encoder turns a few test frames into H.264; gives up after a few
/// seconds, should a driver hang.
fn encodes(encoder: &str) -> bool {
    let desc = format!(
        "videotestsrc num-buffers=3 ! video/x-raw,format=NV12,width=322,height=182,framerate=30/1 ! {encoder} ! h264parse ! fakesink"
    );
    let Ok(mut child) = Command::new("gst-launch-1.0")
        .arg("-q")
        .args(desc.split_whitespace())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < until => std::thread::sleep(std::time::Duration::from_millis(20)),
            _ => {
                child.kill().ok();
                child.wait().ok();
                log::warn!("the encoder hung: {encoder}");
                return false;
            }
        }
    }
}

/// How recordings are made here, or what is missing (a list of package hints).
pub fn plan() -> Result<Plan, String> {
    static PLAN: OnceLock<Result<Plan, String>> = OnceLock::new();
    PLAN.get_or_init(|| {
        let mut missing = Vec::new();
        if !has_element("pipewiresrc") {
            missing.push("GStreamer with the PipeWire plugin (gst-plugin-pipewire)");
        }
        // An encoder can be there and still not work: VA-API on a graphics
        // card without H.264, or Fedora's empty stand-in for OpenH264.
        let encoder = ENCODERS
            .iter()
            .find(|(needs, enc)| needs.iter().all(|e| has_element(e)) && encodes(enc))
            .map(|(_, enc)| *enc)
            .unwrap_or_else(|| {
                missing.push(
                    "a working H.264 encoder (gst-plugin-va, gst-plugins-ugly with x264, or OpenH264; \
                     on Fedora the openh264 package from the Cisco repository)",
                );
                ""
            });
        let mux = if has_element("mp4mux") {
            Some(Mux::Mp4)
        } else if has_element("mpegtsmux") && has_program("ffmpeg") {
            Some(Mux::TsThenFfmpeg)
        } else {
            missing.push("gst-plugins-good (or ffmpeg)");
            None
        };
        let audio = aac_encoder();
        match (missing.is_empty(), mux) {
            (true, Some(mux)) => Ok(Plan { encoder, mux, audio }),
            _ => Err(missing.join(", ")),
        }
    })
    .clone()
}

impl Plan {
    /// The encoder and container, for `nexshot --check`.
    pub fn describe(&self) -> String {
        let enc = self.encoder.split_whitespace().find(|w| w.ends_with("enc")).unwrap_or(self.encoder);
        let mux = match self.mux {
            Mux::Mp4 => "mp4mux",
            Mux::TsThenFfmpeg => "mpegtsmux + ffmpeg",
        };
        format!("{enc}, {mux}")
    }

}

/// Whether videos can have sound here.
pub fn sound_available() -> bool {
    plan().is_ok_and(|p| p.audio.is_some())
}

/// How long gst-launch gets to end after it was asked to.
const STOP_GRACE: Duration = Duration::from_secs(8);

/// A recording in progress.
pub struct Job {
    pid: u32,
    discard: Arc<AtomicBool>,
    /// Set once the process has ended, so its number is never signalled again.
    exited: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    /// Set when the process did not end in time after stop and was killed.
    forced: Arc<AtomicBool>,
    grace: Duration,
}

impl Job {
    fn new(pid: u32, exited: Arc<AtomicBool>, forced: Arc<AtomicBool>) -> Self {
        let stopping = Arc::new(AtomicBool::new(false));
        Job { pid, discard: Arc::new(AtomicBool::new(false)), exited, stopping, forced, grace: STOP_GRACE }
    }

    /// Ends the recording; the file is finished and reported through the channel.
    pub fn stop(&self) {
        if self.exited.load(Ordering::SeqCst) || self.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        // gst-launch -e turns SIGINT into end-of-stream, which closes the file properly.
        unsafe {
            libc::kill(self.pid as i32, libc::SIGINT);
        }
        // Now and then pipewiresrc keeps gst-launch from ending: with
        // xdg-desktop-portal-wlr it may wait on a frame time far ahead. The
        // file is written in fragments, so what is on disk plays; the process
        // gets killed rather than waited for.
        let (pid, exited, forced, grace) = (self.pid, Arc::clone(&self.exited), Arc::clone(&self.forced), self.grace);
        std::thread::spawn(move || {
            let step = Duration::from_millis(50);
            let mut waited = Duration::ZERO;
            while waited < grace {
                if exited.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(step);
                waited += step;
            }
            if !exited.load(Ordering::SeqCst) {
                log::warn!("gst-launch did not end after {grace:?}; killing it");
                forced.store(true, Ordering::SeqCst);
                unsafe {
                    libc::kill(pid as i32, libc::SIGKILL);
                }
            }
        });
    }

    /// Ends the recording and throws the file away.
    pub fn cancel(&self) {
        self.discard.store(true, Ordering::SeqCst);
        self.stop();
    }
}

/// The GStreamer pipeline, as arguments for gst-launch-1.0. It joins them
/// itself; a quoted file location stays one value even with spaces in it.
fn pipeline(plan: &Plan, source: &Source, width: u32, height: u32, fps: u32, sound: Sound, file: &Path) -> Vec<String> {
    let mux = match plan.mux {
        // In one-second fragments: what is written plays even if the process
        // never gets to finish the file.
        Mux::Mp4 => "mp4mux fragment-duration=1000",
        Mux::TsThenFfmpeg => "mpegtsmux",
    };
    let video = format!(
        "-e -q {src} \
         ! videoconvert ! videoscale ! videorate \
         ! video/x-raw,format=NV12,width={width},height={height},framerate={fps}/1,pixel-aspect-ratio=1/1 \
         ! {enc} ! h264parse",
        src = source.element("do-timestamp=true keepalive-time=500 always-copy=true"),
        enc = plan.encoder,
    );
    // An audio capture stream; with stream.capture.sink PipeWire gives the
    // monitor of the default output instead of the default microphone.
    let source = |sink: bool| {
        format!(
            "pipewiresrc do-timestamp=true stream-properties=\"props,media.type=Audio,media.category=Capture{}\" \
             ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2",
            if sink { ",stream.capture.sink=true" } else { "" }
        )
    };
    let sources: Vec<String> = [(sound.system, true), (sound.mic, false)]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, sink)| source(sink))
        .collect();
    let desc = match plan.audio {
        Some(aac) if sound.any() => {
            let audio = if let [one] = sources.as_slice() {
                format!("{one} ! {aac} ! queue ! mux.")
            } else {
                let inputs: Vec<String> = sources.iter().map(|s| format!("{s} ! queue ! amix.")).collect();
                format!("{} audiomixer name=amix ! audioconvert ! {aac} ! queue ! mux.", inputs.join(" "))
            };
            format!("{video} ! queue ! mux. {audio} {mux} name=mux ! filesink")
        }
        _ => format!("{video} ! {mux} ! filesink"),
    };
    let mut args: Vec<String> = desc.split_whitespace().map(String::from).collect();
    let file = file.display().to_string().replace('\\', "\\\\").replace('"', "\\\"");
    args.push(format!("location=\"{file}\""));
    args
}

/// Starts writing PipeWire node `node` to `out` (an .mp4 path). The outcome
/// arrives as [`Msg::RecordingDone`]: the file, None if discarded, or an error.
pub fn start(source: &Source, width: u32, height: u32, fps: u32, sound: Sound, out: PathBuf, tx: Sender<Msg>) -> Result<Job, String> {
    let plan = plan()?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // Written beside the target under a hidden name until it is complete.
    let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = if plan.mux == Mux::Mp4 { "mp4" } else { "ts" };
    let part = out.with_file_name(format!(".{name}.part.{ext}"));
    if source.crop.is_some() && !has_element("videocrop") {
        return Err("gst-plugins-good (videocrop)".into());
    }
    let args = pipeline(&plan, source, width, height, fps, sound, &part);
    log::info!("recording: gst-launch-1.0 {}", args.join(" "));
    let mut cmd = Command::new("gst-launch-1.0");
    source.hand_to(&mut cmd);
    let mut child = cmd
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("gst-launch-1.0: {e}"))?;
    let exited = Arc::new(AtomicBool::new(false));
    let forced = Arc::new(AtomicBool::new(false));
    let job = Job::new(child.id(), Arc::clone(&exited), Arc::clone(&forced));
    let discard2 = Arc::clone(&job.discard);
    let exited2 = exited;
    std::thread::spawn(move || {
        let mut err = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut err);
        }
        let status = child.wait();
        exited2.store(true, Ordering::SeqCst);
        let result = if discard2.load(Ordering::SeqCst) {
            std::fs::remove_file(&part).ok();
            Ok(None)
        } else {
            match status {
                Ok(s) if (s.success() || forced.load(Ordering::SeqCst)) && part.metadata().is_ok_and(|m| m.len() > 0) => {
                    finish(&plan, &part, &out).map(Some)
                }
                _ => {
                    std::fs::remove_file(&part).ok();
                    let tail: Vec<&str> = err.lines().rev().take(3).collect();
                    let msg = tail.into_iter().rev().collect::<Vec<_>>().join(" ");
                    Err(if msg.is_empty() { "the recording stopped without a file".into() } else { msg })
                }
            }
        };
        let _ = tx.send(Msg::RecordingDone(result));
    });
    Ok(job)
}

/// Whether frames can be read at all; scroll capture needs nothing more.
pub fn frames_available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| has_element("pipewiresrc"))
}

/// Reads PipeWire node `node` as BGRx frames of `width` × `height`, at most 15
/// a second; the newest wins if `on_frame` is slow. `on_end` gets the last
/// error lines if the process failed.
pub fn start_frames(
    source: &Source,
    width: u32,
    height: u32,
    mut on_frame: impl FnMut(&[u8]) + Send + 'static,
    on_end: impl FnOnce(Option<String>) + Send + 'static,
) -> Result<Job, String> {
    let desc = format!(
        "-q {} ! videorate max-rate=15 \
         ! videoconvert ! videoscale \
         ! video/x-raw,format=BGRx,width={width},height={height},pixel-aspect-ratio=1/1 \
         ! queue leaky=downstream max-size-buffers=2 ! fdsink fd=1 sync=false",
        source.element("do-timestamp=true always-copy=true")
    );
    let args: Vec<&str> = desc.split_whitespace().collect();
    log::info!("reading frames: gst-launch-1.0 {}", args.join(" "));
    let mut cmd = Command::new("gst-launch-1.0");
    source.hand_to(&mut cmd);
    let mut child = cmd
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("gst-launch-1.0: {e}"))?;
    let exited = Arc::new(AtomicBool::new(false));
    let forced = Arc::new(AtomicBool::new(false));
    let job = Job::new(child.id(), Arc::clone(&exited), Arc::clone(&forced));
    let exited2 = exited;
    let mut stdout = child.stdout.take().ok_or("no pipe")?;
    std::thread::spawn(move || {
        let mut frame = vec![0u8; width as usize * height as usize * 4];
        while stdout.read_exact(&mut frame).is_ok() {
            on_frame(&frame);
        }
        let mut err = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut err);
        }
        let status = child.wait();
        exited2.store(true, Ordering::SeqCst);
        let failed = !status.is_ok_and(|s| s.success()) && !forced.load(Ordering::SeqCst);
        let tail: Vec<&str> = err.lines().rev().take(3).collect();
        let msg = tail.into_iter().rev().collect::<Vec<_>>().join(" ");
        on_end(failed.then(|| if msg.is_empty() { "the frame reader stopped".into() } else { msg }));
    });
    Ok(job)
}

/// Turns the finished part file into the MP4 at `out`.
fn finish(plan: &Plan, part: &Path, out: &Path) -> Result<PathBuf, String> {
    match plan.mux {
        Mux::Mp4 => std::fs::rename(part, out).map_err(|e| format!("{}: {e}", out.display()))?,
        Mux::TsThenFfmpeg => {
            let status = Command::new("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
                .arg(part)
                .args(["-c", "copy", "-movflags", "+faststart"])
                .arg(out)
                .stdin(Stdio::null())
                .status()
                .map_err(|e| format!("ffmpeg: {e}"))?;
            if !status.success() {
                // Keep the recording rather than lose it.
                let ts = out.with_extension("ts");
                std::fs::rename(part, &ts).ok();
                return Ok(ts);
            }
            std::fs::remove_file(part).ok();
        }
    }
    Ok(out.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SILENT: Sound = Sound { system: false, mic: false };

    #[test]
    fn pipeline_names_node_size_and_file() {
        let plan = Plan { encoder: "x264enc", mux: Mux::TsThenFfmpeg, audio: Some("fdkaacenc") };
        let args = pipeline(&plan, &Source::node(77), 1440, 810, 30, SILENT, Path::new("/tmp/a b.ts")).join(" ");
        assert!(args.starts_with("-e -q pipewiresrc path=77 "));
        assert!(args.contains("width=1440,height=810,framerate=30/1"));
        assert!(args.ends_with("h264parse ! mpegtsmux ! filesink location=\"/tmp/a b.ts\""));
        assert!(!args.contains("Audio"), "silent unless asked");
    }

    #[test]
    fn sound_takes_the_output_the_microphone_or_both_mixed() {
        let plan = Plan { encoder: "x264enc", mux: Mux::TsThenFfmpeg, audio: Some("fdkaacenc") };
        let file = Path::new("/tmp/v.ts");
        let system = pipeline(&plan, &Source::node(7), 640, 480, 30, Sound { system: true, mic: false }, file).join(" ");
        assert_eq!(system.matches("media.type=Audio").count(), 1);
        assert!(system.contains("stream.capture.sink=true"));
        assert!(!system.contains("audiomixer"));
        assert!(system.contains("! fdkaacenc ! queue ! mux."));
        assert!(system.ends_with("mpegtsmux name=mux ! filesink location=\"/tmp/v.ts\""));

        let mic = pipeline(&plan, &Source::node(7), 640, 480, 30, Sound { system: false, mic: true }, file).join(" ");
        assert_eq!(mic.matches("media.type=Audio").count(), 1);
        assert!(!mic.contains("stream.capture.sink"));

        let both = pipeline(&plan, &Source::node(7), 640, 480, 30, Sound { system: true, mic: true }, file).join(" ");
        assert_eq!(both.matches("media.type=Audio").count(), 2);
        assert_eq!(both.matches("! queue ! amix.").count(), 2);
        assert!(both.contains("audiomixer name=amix ! audioconvert ! fdkaacenc ! queue ! mux."));

        // No AAC encoder: the video is made all the same, silent.
        let none = Plan { audio: None, ..plan };
        let silent = pipeline(&none, &Source::node(7), 640, 480, 30, Sound { system: true, mic: true }, file).join(" ");
        assert!(!silent.contains("Audio") && silent.contains("h264parse ! mpegtsmux ! filesink"));
    }

    #[test]
    fn a_portal_source_hands_on_its_remote_and_cuts_the_area() {
        let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let raw = fd.as_raw_fd();
        let crop = Crop { full: (2880, 1800), left: 10, top: 20, right: 30, bottom: 40 };
        let source = Source { node: 5, fd: Some(Arc::new(fd)), crop: Some(crop) };
        let plan = Plan { encoder: "x264enc", mux: Mux::Mp4, audio: None };
        let args = pipeline(&plan, &source, 640, 480, 30, SILENT, Path::new("/tmp/v.mp4")).join(" ");
        assert!(args.starts_with(&format!("-e -q pipewiresrc fd={raw} path=5 ")), "{args}");
        assert!(args.contains("video/x-raw,width=2880,height=1800 ! videocrop left=10 top=20 right=30 bottom=40 !"));

        // The child process sees the remote under the same number.
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(format!("[ -e /proc/self/fd/{raw} ]"));
        source.hand_to(&mut cmd);
        assert!(cmd.status().unwrap().success(), "the remote did not reach the child");
        let mut plain = Command::new("sh");
        plain.arg("-c").arg(format!("[ -e /proc/self/fd/{raw} ]"));
        assert!(!plain.status().unwrap().success(), "without hand_to it stays closed");
    }

    /// The cut in a real GStreamer: a picture whose left half is black and
    /// right half white; cutting off the left half leaves only white.
    #[test]
    fn the_cut_works_in_gstreamer() {
        // NEXSHOT_NEED_GST=1 (the package checks) makes a missing element fail.
        if !has_element("videocrop") || !has_element("videotestsrc") || !has_element("videobox") {
            assert!(std::env::var_os("NEXSHOT_NEED_GST").is_none(), "GStreamer elements missing");
            eprintln!("skipped: no gst-plugins-good here");
            return;
        }
        let source = Source { node: 0, fd: None, crop: Some(Crop { full: (64, 32), left: 32, top: 0, right: 0, bottom: 0 }) };
        let desc = source.element("");
        let cut = desc.split_once(" ! ").unwrap().1;
        let out = std::env::temp_dir().join(format!("nexshot-cut-{}.raw", std::process::id()));
        // A black square, widened by a white box to its right.
        let pipe = format!(
            "-q videotestsrc num-buffers=1 pattern=solid-color foreground-color=0xff000000 \
             ! video/x-raw,width=32,height=32,format=BGRx ! videobox right=-32 fill=white ! {cut} \
             ! videoconvert ! video/x-raw,format=GRAY8 ! filesink location={}",
            out.display()
        );
        let ok = Command::new("gst-launch-1.0").args(pipe.split_whitespace()).status().unwrap().success();
        let px = std::fs::read(&out).unwrap_or_default();
        std::fs::remove_file(&out).ok();
        assert!(ok);
        assert_eq!(px.len(), 32 * 32, "the cut is 32 wide");
        assert!(px.iter().all(|&v| v > 200), "only the white half is left");
    }

    /// The probe tells an encoder that makes H.264 from one that does not.
    #[test]
    fn the_probe_notices_an_encoder_that_does_not_encode() {
        if !has_element("videotestsrc") || !has_element("h264parse") {
            return;
        }
        assert!(!encodes("videoconvert"), "raw frames are no H.264");
        assert!(!encodes("no-such-encoder"));
        for (needs, enc) in ENCODERS {
            if needs.iter().all(|e| has_element(e)) {
                assert!(encodes(enc), "{} is there and works", needs[0]);
            }
        }
    }

    /// The real pipeline with a test picture, once with every encoder that is
    /// there, at a size no encoder likes: each must take the frames.
    #[test]
    fn every_encoder_takes_the_frames() {
        let Ok(here) = plan() else { return };
        let dir = std::env::temp_dir().join(format!("nexshot-enc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut tried = Vec::new();
        for (needs, enc) in ENCODERS {
            if !needs.iter().all(|e| has_element(e)) {
                continue;
            }
            let plan = Plan { encoder: enc, mux: here.mux, audio: None };
            let mut args = pipeline(&plan, &Source::node(0), 322, 182, 30, Sound { system: false, mic: false }, &dir.join("v"));
            let at = args.iter().position(|a| a == "path=0").unwrap();
            let end = at + args[at..].iter().position(|a| a == "!").unwrap();
            args.splice(at - 1..end, ["videotestsrc".to_string(), "num-buffers=15".to_string()]);
            let out = Command::new("gst-launch-1.0").args(&args).output().unwrap();
            assert!(out.status.success(), "{}: {}", needs[0], String::from_utf8_lossy(&out.stdout));
            tried.push(needs[0]);
        }
        std::fs::remove_dir_all(&dir).ok();
        eprintln!("encoders tried: {tried:?}");
    }

    /// A gst-launch that will not end after stop is killed after the grace
    /// time, and the job knows it was.
    #[test]
    fn a_process_that_will_not_end_is_killed() {
        use std::os::unix::process::ExitStatusExt;
        for (script, stubborn) in [("trap '' INT; exec sleep 30", true), ("exec sleep 30", false)] {
            let mut child = Command::new("sh").args(["-c", script]).spawn().unwrap();
            let exited = Arc::new(AtomicBool::new(false));
            let forced = Arc::new(AtomicBool::new(false));
            let mut job = Job::new(child.id(), Arc::clone(&exited), Arc::clone(&forced));
            job.grace = Duration::from_millis(300);
            std::thread::sleep(Duration::from_millis(200));
            let begun = std::time::Instant::now();
            job.stop();
            let status = child.wait().unwrap();
            exited.store(true, Ordering::SeqCst);
            assert!(begun.elapsed() < Duration::from_secs(3), "{script}: still waiting");
            std::thread::sleep(Duration::from_millis(400));
            assert_eq!(forced.load(Ordering::SeqCst), stubborn, "{script}");
            let signal = if stubborn { libc::SIGKILL } else { libc::SIGINT };
            assert_eq!(status.signal(), Some(signal), "{script}");
        }
    }

    /// A recording whose process is killed instead of ending still plays up
    /// to its last whole fragment.
    #[test]
    fn a_killed_recording_still_plays() {
        let Ok(plan) = plan() else {
            assert!(std::env::var_os("NEXSHOT_NEED_GST").is_none(), "no recording here");
            return eprintln!("skipped: no recording here");
        };
        if plan.mux != Mux::Mp4 || !has_element("qtdemux") {
            return eprintln!("skipped: no mp4mux");
        }
        let dir = std::env::temp_dir().join(format!("nexshot-killed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("part.mp4");
        let mut args = pipeline(&plan, &Source::node(0), 322, 182, 30, SILENT, &part);
        let at = args.iter().position(|a| a == "path=0").unwrap();
        let end = at + args[at..].iter().position(|a| a == "!").unwrap();
        args.splice(at - 1..end, ["videotestsrc".to_string(), "is-live=true".to_string()]);
        let mut child = Command::new("gst-launch-1.0").args(&args).spawn().unwrap();
        std::thread::sleep(Duration::from_secs(3));
        child.kill().unwrap();
        child.wait().unwrap();
        let out = Command::new("gst-launch-1.0")
            .args(["-v", "filesrc"])
            .arg(format!("location={}", part.display()))
            .args(["!", "qtdemux", "!", "h264parse", "!", "fakesink", "silent=false"])
            .output()
            .unwrap();
        std::fs::remove_dir_all(&dir).ok();
        let text = String::from_utf8_lossy(&out.stdout);
        let frames = text.lines().filter(|l| l.contains("chain")).count();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(frames >= 15, "only {frames} frames");
    }

    /// Runs the real pipeline for two seconds with a test picture in place of
    /// the screen and the computer's sound, and checks the MP4 has both tracks.
    #[test]
    #[ignore]
    fn sound_pipeline_records() {
        let plan = plan().expect("recording works here");
        assert!(plan.audio.is_some(), "no AAC encoder");
        let dir = std::env::temp_dir().join(format!("nexshot-sound-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ext = if plan.mux == Mux::Mp4 { "mp4" } else { "ts" };
        let part = dir.join(format!("part.{ext}"));
        let mut args = pipeline(&plan, &Source::node(0), 320, 240, 30, Sound { system: true, mic: false }, &part);
        // The screen's source, up to its first link, becomes a test picture.
        let at = args.iter().position(|a| a == "path=0").unwrap();
        let end = at + args[at..].iter().position(|a| a == "!").unwrap();
        args.splice(at - 1..end, ["videotestsrc".to_string(), "is-live=true".to_string()]);
        let mut child = Command::new("gst-launch-1.0").args(&args).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
        assert!(child.wait().unwrap().success());
        let out = finish(&plan, &part, &dir.join("v.mp4")).unwrap();
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=codec_type", "-of", "csv=p=0"])
            .arg(&out)
            .output()
            .unwrap();
        let kinds = String::from_utf8_lossy(&probe.stdout).to_string();
        std::fs::remove_dir_all(&dir).ok();
        assert!(kinds.contains("video") && kinds.contains("audio"), "tracks: {kinds}");
    }
}
