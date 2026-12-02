//! Screen recording: one thread per recording. Video = Windows.Graphics.Capture of the main monitor at
//! 30 fps; audio = microphone + PC sound (WASAPI loopback), both converted to 48 kHz stereo by WASAPI and
//! mixed on the wall clock (a silent source simply contributes zeros); both go through the Media Foundation
//! sink writer into an H.264/AAC MP4. The thread exists only while recording.

use super::screen::{self, Grab};
use crate::event::{Event, Sender};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::core::*;

const FPS: u64 = 30;
const HNS: u64 = 10_000_000;
const RATE: u64 = 48_000;
/// Most audio a source may run ahead of the mix (its clock drifts against ours), in samples (stereo).
const MAX_LAG: usize = (RATE as usize / 4) * 2;

/// A running recording. Dropping it does not stop it; call `stop` (or `finish` when quitting).
pub struct Recording {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub started: Instant,
}

impl Recording {
    /// Starts recording the main monitor into `path`. The thread reports `capture.rec_done` (path, error).
    pub fn start(path: PathBuf, mic: bool, pc: bool, out: Sender) -> Option<Recording> {
        let stop = Arc::new(AtomicBool::new(false));
        let (s, p) = (stop.clone(), path);
        let spawned = std::thread::Builder::new().name("capture.record".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
            }
            let r = run(&p, mic, pc, &s);
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
            if let Err(e) = &r {
                crate::log_warn!("capture: recording failed: {e}");
                let _ = std::fs::remove_file(&p);
            }
            let err = r.err().map(|e| e.message().to_string());
            out.send(Event::Custom("capture.rec_done", serde_json::json!({ "path": p, "error": err })));
        });
        let thread = spawned.map_err(|e| crate::log_warn!("capture: recording thread not started: {e}")).ok()?;
        Some(Recording { stop, thread: Some(thread), started: Instant::now() })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Quitting: stop and give the writer up to 3 s to finish the file (an MP4 without its index is lost).
    pub fn finish(mut self) {
        self.stop();
        let Some(t) = self.thread.take() else { return };
        let start = Instant::now();
        while !t.is_finished() && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        if t.is_finished() {
            let _ = t.join();
        }
    }
}

/// One WASAPI capture stream (microphone, or loopback of the default output) as interleaved stereo f32.
struct Tap {
    client: IAudioClient,
    cap: IAudioCaptureClient,
    fifo: VecDeque<f32>,
}

impl Tap {
    fn open(loopback: bool) -> Result<Tap> {
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let fmt = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: 2,
                nSamplesPerSec: RATE as u32,
                nAvgBytesPerSec: RATE as u32 * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            // WASAPI converts whatever the device runs at into our format.
            let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if loopback {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)?;
            let cap: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Tap { client, cap, fifo: VecDeque::new() })
        }
    }

    /// Moves every packet WASAPI holds into the fifo.
    fn pull(&mut self) {
        unsafe {
            while self.cap.GetNextPacketSize().unwrap_or(0) > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                if self.cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                    return;
                }
                let n = frames as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.fifo.extend(std::iter::repeat_n(0.0, n));
                } else {
                    self.fifo.extend(std::slice::from_raw_parts(data as *const f32, n));
                }
                let _ = self.cap.ReleaseBuffer(frames);
            }
        }
        trim_lag(&mut self.fifo);
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Drops the oldest samples when a source ran too far ahead (keeps whole stereo frames).
fn trim_lag(fifo: &mut VecDeque<f32>) {
    if fifo.len() > MAX_LAG {
        let extra = (fifo.len() - MAX_LAG) & !1;
        fifo.drain(..extra);
    }
}

/// Mixes `frames` stereo frames from every fifo (missing samples are silence) into 16-bit PCM.
fn mix(fifos: &mut [&mut VecDeque<f32>], frames: usize, out: &mut Vec<i16>) {
    out.clear();
    for _ in 0..frames * 2 {
        let s: f32 = fifos.iter_mut().map(|f| f.pop_front().unwrap_or(0.0)).sum();
        out.push((s.clamp(-1.0, 1.0) * 32767.0) as i16);
    }
}

/// Even dimensions (the H.264 encoder needs them).
fn even(v: u32) -> u32 {
    (v & !1).max(2)
}

fn media_type(set: impl FnOnce(&IMFMediaType) -> Result<()>) -> Result<IMFMediaType> {
    let t = unsafe { MFCreateMediaType()? };
    set(&t)?;
    Ok(t)
}

fn pair(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

fn run(path: &std::path::Path, mic: bool, pc: bool, stop: &AtomicBool) -> Result<()> {
    let (dev, ctx) = screen::device()?;
    let main = screen::monitors().first().map(|m| m.0).ok_or_else(|| Error::new(E_FAIL, "no monitor"))?;
    let grab = Grab::monitor(&dev, main, true)?;
    let (w, h) = (even(grab.w), even(grab.h));
    let staging = screen::texture(&dev, grab.w, grab.h, true)?;

    let mut taps: Vec<Tap> = Vec::new();
    for (on, loopback) in [(mic, false), (pc, true)] {
        if on {
            match Tap::open(loopback) {
                Ok(t) => taps.push(t),
                Err(e) => crate::log_warn!("capture: audio source (loopback={loopback}) unavailable: {e}"),
            }
        }
    }

    // Hardware encoders first; some refuse RGB input, then the software encoder does it.
    let (writer, vs, audio) = match writer(path, w, h, !taps.is_empty(), true) {
        Ok(v) => v,
        Err(e) => {
            crate::log_info!("capture: hardware encoder unavailable ({e}), using software");
            writer(path, w, h, !taps.is_empty(), false)?
        }
    };
    unsafe { writer.BeginWriting()? };

    let start = Instant::now();
    let (mut frame, mut written) = (0u64, 0u64);
    let mut pcm: Vec<i16> = Vec::new();
    let frame_hns = HNS / FPS;
    while !stop.load(Ordering::Relaxed) {
        let now = start.elapsed().as_nanos() as u64 / 100;
        if now >= frame * frame_hns {
            // Without a new frame the staging copy still holds the last one (a static screen).
            grab.next_into(&ctx, &staging);
            write_video(&writer, vs, &ctx, &staging, (w, h), ((frame * frame_hns) as i64, frame_hns as i64))?;
            // Fell behind (a slow encoder): skip the missed slots instead of bursting.
            frame = (frame + 1).max(now / frame_hns);
        }
        if let Some(s) = audio {
            taps.iter_mut().for_each(Tap::pull);
            let due = (now * RATE / HNS).saturating_sub(written);
            if due >= RATE / 100 {
                let mut fifos: Vec<&mut VecDeque<f32>> = taps.iter_mut().map(|t| &mut t.fifo).collect();
                mix(&mut fifos, due as usize, &mut pcm);
                write_audio(&writer, s, &pcm, (written * HNS / RATE) as i64, (due * HNS / RATE) as i64)?;
                written += due;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(taps);
    unsafe { writer.Finalize() }
}

/// A sink writer for an H.264 (+ AAC when `audio`) MP4 at `path`: (writer, video stream, audio stream).
fn writer(path: &std::path::Path, w: u32, h: u32, audio: bool, hw: bool) -> Result<(IMFSinkWriter, u32, Option<u32>)> {
    let writer = unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.ok_or_else(|| Error::from(E_FAIL))?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, hw as u32)?;
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attrs)?
    };
    let bitrate = ((w as u64 * h as u64 * FPS) / 7).clamp(4_000_000, 40_000_000) as u32;
    let vout = media_type(|t| unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS as u32, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))
    })?;
    let vin = media_type(|t| unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS as u32, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        // Positive stride = top-down rows, as the capture delivers them.
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4)
    })?;
    let vs = unsafe { writer.AddStream(&vout)? };
    unsafe { writer.SetInputMediaType(vs, &vin, None)? };
    let audio = if !audio {
        None
    } else {
        let aout = media_type(|t| unsafe {
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)
        })?;
        let ain = media_type(|t| unsafe {
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE as u32 * 4)
        })?;
        let s = unsafe { writer.AddStream(&aout)? };
        unsafe { writer.SetInputMediaType(s, &ain, None)? };
        Some(s)
    };
    Ok((writer, vs, audio))
}

fn sample(buf: &IMFMediaBuffer, ts: i64, dur: i64) -> Result<IMFSample> {
    unsafe {
        let s = MFCreateSample()?;
        s.AddBuffer(buf)?;
        s.SetSampleTime(ts)?;
        s.SetSampleDuration(dur)?;
        Ok(s)
    }
}

fn write_video(
    writer: &IMFSinkWriter,
    stream: u32,
    ctx: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    staging: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    (w, h): (u32, u32),
    (ts, dur): (i64, i64),
) -> Result<()> {
    use windows::Win32::Graphics::Direct3D11::*;
    let row = (w * 4) as usize;
    let len = row * h as usize;
    unsafe {
        let buf = MFCreateMemoryBuffer(len as u32)?;
        let mut dst = std::ptr::null_mut();
        buf.Lock(&mut dst, None, None)?;
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        let mapped = ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m));
        if mapped.is_ok() {
            for y in 0..h as usize {
                std::ptr::copy_nonoverlapping((m.pData as *const u8).add(y * m.RowPitch as usize), dst.add(y * row), row);
            }
            ctx.Unmap(staging, 0);
        }
        buf.Unlock()?;
        mapped?;
        buf.SetCurrentLength(len as u32)?;
        writer.WriteSample(stream, &sample(&buf, ts, dur)?)
    }
}

fn write_audio(writer: &IMFSinkWriter, stream: u32, pcm: &[i16], ts: i64, dur: i64) -> Result<()> {
    let len = std::mem::size_of_val(pcm);
    unsafe {
        let buf = MFCreateMemoryBuffer(len as u32)?;
        let mut dst = std::ptr::null_mut();
        buf.Lock(&mut dst, None, None)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, dst, len);
        buf.Unlock()?;
        buf.SetCurrentLength(len as u32)?;
        writer.WriteSample(stream, &sample(&buf, ts, dur)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_sums_clamps_and_fills_silence() {
        let mut a: VecDeque<f32> = [0.5, -0.5, 0.75, 0.75].into();
        let mut b: VecDeque<f32> = [0.25, -0.25].into();
        let mut out = Vec::new();
        mix(&mut [&mut a, &mut b], 2, &mut out);
        assert_eq!(out, vec![(0.75 * 32767.0) as i16, (-0.75 * 32767.0) as i16, 24575, 24575]);
        mix(&mut [&mut a, &mut b], 1, &mut out);
        assert_eq!(out, vec![0, 0], "drained sources are silence");
        let mut loud: VecDeque<f32> = [1.0, 1.0].into();
        let mut loud2: VecDeque<f32> = [1.0, -3.0].into();
        mix(&mut [&mut loud, &mut loud2], 1, &mut out);
        assert_eq!(out, vec![32767, -32767]);
    }

    #[test]
    fn lag_is_trimmed_to_whole_frames() {
        let mut f: VecDeque<f32> = std::iter::repeat_n(0.0, MAX_LAG + 7).collect();
        trim_lag(&mut f);
        assert!(f.len() <= MAX_LAG + 1 && (MAX_LAG + 7 - f.len()) % 2 == 0);
    }

    #[test]
    fn even_sizes() {
        assert_eq!(even(1921), 1920);
        assert_eq!(even(1080), 1080);
        assert_eq!(even(1), 2);
    }
}
