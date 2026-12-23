//! A stand-in for yt-dlp in process tests. Built only with
//! `cargo build --features test-tools --bin claws-fixture-tool`; never bundled.
//!
//! It speaks the same marker protocol Claws asks yt-dlp for (CLAWSFMT, CLAWS progress,
//! CLAWSPP, CLAWSDONE), writes its files under `-P <dir>`, and can hold a child process
//! open so process-tree shutdown can be tested.
//!
//!   claws-fixture-tool -P <dir> [--scenario ok|fail|hang|hold-tree] [--bytes N] [--name clip]
//!
//! When Claws itself runs it as yt-dlp, the scenario and name come from the job's link,
//! `https://fixture.invalid/<scenario>[/<name>[/<planned bytes>[/<merged extension>]]]`. Literal
//! text in front of the first field of `-o` (a folder and a number) is put in front of each
//! file's name, as yt-dlp would, and every start is appended to `fixture-starts.log` two folders above `-P` (the output folder
//! of a work folder), with the selection it was given (`-S` and `--merge-output-format`).
//!
//! ok    two streams (video, audio) with progress, a merge, then CLAWSDONE; exit 0
//! merge-hold  like ok, but the merge lasts until `fixture-merge-release` exists in the output
//!             folder (at most 30 s), so tests can keep several jobs processing at once
//! ok-fast  like ok, but the merge does not pause (for races with a late notification)
//! ok-subs  like ok-fast, and it leaves caption files `<name>.en.srt` and `<name>.es.srt` next to
//!          the merged file, as yt-dlp does for `--write-subs`
//! ok-preconvert  like ok, with a postprocessor that yt-dlp runs before the download first
//! late-progress  like ok, but the merge is announced on stderr before the last stream's
//!                progress reaches stdout (pipe reordering); `fixture-late.log` marks it sent
//! fail  one stream that stops halfway with an ERROR line; exit 1
//! fail-preconvert  a pre-download postprocessor, then a stream that stops with a network error
//! hang  starts a stream and then waits forever (for pause/cancel tests)
//! hold  says HELD, then waits until `fixture-release` exists in `-P`, a minute at most, so that
//!       nothing outlives a failed test for long
//! hold-tree    starts a `hold` as a child, names it on a CHILD line, then does the same itself
//! hold-file    like hold, and it keeps `<name>.held` in `-P` open without sharing it
//! leave-child  starts a `hold` that shares its output, names it on a CHILD line and exits 0
//! ok-leave-child    like ok-fast, and it leaves a `hold-file` that shares its output
//! fail-leave-child  like fail, and it leaves the same
//!
//! Transcript runs (`--skip-download` with `--write-subs` or `--write-auto-subs`):
//! captions        writes `<name>.<lang>.vtt` (rolling captions for automatic ones) and
//!                 names it on a CLAWSCAPTIONS line, as yt-dlp's `after_video` print does
//! captions-hang   writes the captions file, then waits forever (for cancel tests)
//! captions-empty  writes a captions file with no cues
//! captions-none   names no file: the site has no captions in that language
//! A captions scenario started without `--skip-download` fails: no media may be fetched.
//!
//! Copied as ffmpeg.exe or ffprobe.exe it does just enough of what Claws asks those for, and always
//! leaves a quiet `hold` behind. Every start is a line in `fixture-tools.log` beside it.
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

/// Starts this tool again, and leaves it running when this one ends: the tests check what
/// becomes of it. It shares this one's output unless `quiet`.
fn start_child(dir: &std::path::Path, scenario: &str, name: &str, quiet: bool) -> u32 {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["-P", &dir.to_string_lossy(), "--scenario", scenario, "--name", &format!("{name}-child")]);
    if quiet {
        child.stdout(std::process::Stdio::null());
    }
    #[allow(clippy::zombie_processes)]
    let child = child.spawn().expect("cannot start the child");
    child.id()
}

/// Until the child holds its file, so that it is really there when this tool ends.
fn wait_for_held(dir: &std::path::Path, name: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !dir.join(format!("{name}-child.held")).exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// ffprobe describes a 30 fps video: 1280x720 and 2 s long for a `.partial` file, and otherwise
/// 1920x1080, or 3840x2160 if the file's name says 2160. ffmpeg writes its last argument if that is
/// a `.partial` file.
fn stand_in(program: &str) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("fixture-tools.log")).unwrap();
    writeln!(log, "{program} {}", args.join(" ")).unwrap();
    start_child(&dir.join("fixture").join("held"), "hold", program, true);
    let last = args.last().map(String::as_str).unwrap_or_default();
    if program == "ffprobe" {
        let (width, height) = if last.ends_with(".partial") { (1280, 720) } else if last.contains("2160") { (3840, 2160) } else { (1920, 1080) };
        println!(r#"{{"streams":[{{"codec_type":"video","codec_name":"h264","pix_fmt":"yuv420p","width":{width},"height":{height},"avg_frame_rate":"30/1","nb_frames":"60"}}],"format":{{"format_name":"mov,mp4","duration":"2.0"}}}}"#);
    } else if last.ends_with(".partial") {
        std::fs::write(last, b"video").unwrap();
        println!("frame=60\nout_time_us=2000000\nprogress=end");
    } else if last == "-filters" {
        println!("gfxcapture");
    }
}

fn main() {
    let program = std::env::current_exe().ok().and_then(|exe| exe.file_stem().map(|name| name.to_string_lossy().to_lowercase()));
    if let Some(program) = program.filter(|name| matches!(name.as_str(), "ffmpeg" | "ffprobe") && std::env::args().nth(1).as_deref() != Some("-P")) {
        return stand_in(&program);
    }
    let mut args = std::env::args().skip(1);
    let mut dir = PathBuf::from(".");
    let mut scenario = "ok".to_string();
    let mut bytes: u64 = 1 << 20;
    let mut name = "clip".to_string();
    let mut prefix = String::new();
    let mut merged_ext = "mp4".to_string();
    let (mut sort, mut merge) = (String::from("-"), String::from("-"));
    let (mut skip_download, mut human_subs, mut auto_subs) = (false, false, false);
    let mut sub_langs = String::from("-");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-P" => dir = PathBuf::from(args.next().expect("-P needs a directory")),
            // Literal text before the template's first field (`%%` is a percent sign) prefixes every file name.
            "-o" => {
                let template = args.next().expect("-o needs a template");
                prefix = template.split("%(").next().unwrap_or_default().replace("%%", "%");
            }
            "-S" => sort = args.next().expect("-S needs a value"),
            "--merge-output-format" => merge = args.next().expect("--merge-output-format needs a value"),
            "--skip-download" => skip_download = true,
            "--write-subs" => human_subs = true,
            "--write-auto-subs" => auto_subs = true,
            // A literal language code arrives escaped as a pattern (`zh\-Hans`).
            "--sub-langs" => sub_langs = args.next().expect("--sub-langs needs a value").replace('\\', ""),
            "--scenario" => scenario = args.next().expect("--scenario needs a value"),
            "--bytes" => bytes = args.next().and_then(|b| b.parse().ok()).expect("--bytes needs a number"),
            "--name" => name = args.next().expect("--name needs a value"),
            link if link.starts_with("https://fixture.invalid/") => {
                let mut parts = link["https://fixture.invalid/".len()..].split('/').filter(|p| !p.is_empty());
                if let Some(s) = parts.next() {
                    scenario = s.to_string();
                }
                if let Some(n) = parts.next() {
                    name = n.to_string();
                }
                if let Some(b) = parts.next().and_then(|b| b.parse().ok()) {
                    bytes = b;
                }
                if let Some(ext) = parts.next() {
                    merged_ext = ext.to_string();
                }
            }
            _ => {}
        }
    }
    std::fs::create_dir_all(&dir).expect("cannot create the output directory");
    let log_dir = dir.clone();
    if !prefix.is_empty() {
        let named = dir.join(format!("{prefix}{name}"));
        name = named.file_name().expect("a file name").to_string_lossy().into_owned();
        dir = named.parent().expect("a folder").to_path_buf();
        std::fs::create_dir_all(&dir).expect("cannot create the template's folder");
    }
    if let Some(output) = log_dir.parent().and_then(|p| p.parent()) {
        use std::io::Write as _;
        if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(output.join("fixture-starts.log")) {
            let kind = match (human_subs, auto_subs) {
                (true, false) => "human",
                (false, true) => "auto",
                (true, true) => "both",
                (false, false) => "-",
            };
            let skip = if skip_download { "yes" } else { "no" };
            let _ = writeln!(log, "{scenario} {name} {} skip={skip} subs={sub_langs} kind={kind} sort={sort} merge={merge}", dir.display());
        }
    }
    let out = std::io::stdout();
    let mut out = out.lock();

    let stream = |out: &mut std::io::StdoutLock<'_>, format: &str, ext: &str, total: u64, stop_at: Option<u64>| {
        let file = dir.join(format!("{name}.f{format}.{ext}"));
        let part = dir.join(format!("{name}.f{format}.{ext}.part"));
        let step = (total / 4).max(1);
        let mut done = 0;
        while done < total {
            if stop_at.is_some_and(|s| done >= s) {
                return None;
            }
            done = (done + step).min(total);
            std::fs::write(&part, vec![0u8; done as usize]).expect("cannot write");
            writeln!(out, "CLAWS|downloading|{done}|{total}|NA|1000000|1|NA|NA|{format}|{}", file.display()).unwrap();
            out.flush().unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::rename(&part, &file).expect("cannot finish the stream");
        writeln!(out, "CLAWS|finished|{total}|{total}|NA|NA|NA|NA|NA|{format}|{}", file.display()).unwrap();
        Some(file)
    };

    match scenario.as_str() {
        "ok" | "merge-hold" | "ok-fast" | "ok-subs" | "ok-preconvert" | "late-progress" | "ok-leave-child" => {
            writeln!(out, "CLAWSFMT|137|{bytes}|NA|140|{}|NA|137+140|NA|NA", bytes / 10).unwrap();
            if scenario == "ok-preconvert" {
                // A postprocessor that yt-dlp runs before the download (a subtitle
                // conversion): the same signal as the merge, but not the final stage.
                eprintln!("CLAWSPP|started|FFmpegSubtitlesConvertor");
                std::thread::sleep(Duration::from_millis(200));
                eprintln!("CLAWSPP|finished|FFmpegSubtitlesConvertor");
            }
            let video = stream(&mut out, "137", "mp4", bytes, None).unwrap();
            let audio = if scenario == "late-progress" {
                // The merge announces itself on stderr; the last stream's transfer lines
                // then reach stdout after Claws has read that announcement, as buffered
                // lines of the other pipe can.
                eprintln!("CLAWSPP|started|Merger");
                std::thread::sleep(Duration::from_millis(300));
                let audio = stream(&mut out, "140", "m4a", bytes / 10, None).unwrap();
                if let Some(output) = dir.parent().and_then(|p| p.parent()) {
                    let _ = std::fs::write(output.join("fixture-late.log"), b"late transfer lines written");
                }
                audio
            } else {
                let audio = stream(&mut out, "140", "m4a", bytes / 10, None).unwrap();
                eprintln!("CLAWSPP|started|Merger");
                audio
            };
            // A merge takes a while (ffmpeg reads and writes the whole file).
            if scenario == "merge-hold" {
                let release = dir.parent().and_then(|p| p.parent()).map(|output| output.join("fixture-merge-release"));
                let deadline = std::time::Instant::now() + Duration::from_secs(30);
                while !release.as_ref().is_some_and(|r| r.exists()) && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
            } else if !matches!(scenario.as_str(), "ok-fast" | "ok-subs" | "ok-leave-child") {
                std::thread::sleep(Duration::from_millis(1500));
            }
            let merged = dir.join(format!("{name}.{merged_ext}"));
            std::fs::write(&merged, b"merged").unwrap();
            let _ = std::fs::remove_file(video);
            let _ = std::fs::remove_file(audio);
            if scenario == "ok-subs" {
                for lang in ["en", "es"] {
                    std::fs::write(dir.join(format!("{name}.{lang}.srt")), format!("1
00:00:01,000 --> 00:00:02,000
fixture {lang}
")).unwrap();
                }
            }
            if scenario == "ok-leave-child" {
                start_child(&dir, "hold-file", &name, false);
                wait_for_held(&dir, &name);
            }
            eprintln!("CLAWSPP|finished|Merger");
            writeln!(out, "CLAWSDONE|{}", merged.display()).unwrap();
        }
        "fail" | "fail-leave-child" => {
            writeln!(out, "CLAWSFMT|18|{bytes}|NA|NA|NA|NA|18|{bytes}|NA").unwrap();
            stream(&mut out, "18", "mp4", bytes, Some(bytes / 2));
            if scenario == "fail-leave-child" {
                start_child(&dir, "hold-file", &name, false);
                wait_for_held(&dir, &name);
            }
            eprintln!("ERROR: fixture: unable to download video data: HTTP Error 403: Forbidden");
            std::process::exit(1);
        }
        "fail-preconvert" => {
            writeln!(out, "CLAWSFMT|18|{bytes}|NA|NA|NA|NA|18|{bytes}|NA").unwrap();
            eprintln!("CLAWSPP|started|FFmpegSubtitlesConvertor");
            eprintln!("CLAWSPP|finished|FFmpegSubtitlesConvertor");
            stream(&mut out, "18", "mp4", bytes, Some(bytes / 2));
            eprintln!("ERROR: fixture: unable to download video data: The read operation timed out");
            std::process::exit(1);
        }
        "hang" => {
            writeln!(out, "CLAWSFMT|18|{bytes}|NA|NA|NA|NA|18|{bytes}|NA").unwrap();
            // Resumes like yt-dlp: an existing partial file is continued, not replaced.
            let part = dir.join(format!("{name}.f18.mp4.part"));
            let mut previous = std::fs::read(&part).unwrap_or_default();
            previous.extend_from_slice(b"partial");
            std::fs::write(&part, &previous).unwrap();
            writeln!(out, "CLAWS|downloading|{}|{bytes}|NA|1000|NA|NA|NA|18|{}", previous.len(), dir.join(format!("{name}.f18.mp4")).display()).unwrap();
            out.flush().unwrap();
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        "hold" | "hold-file" | "hold-tree" | "leave-child" => {
            if scenario == "hold-tree" || scenario == "leave-child" {
                writeln!(out, "CHILD|{}", start_child(&dir, "hold", &name, scenario == "hold-tree")).unwrap();
            }
            #[cfg(windows)]
            let _held = (scenario == "hold-file").then(|| {
                use std::os::windows::fs::OpenOptionsExt;
                std::fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(dir.join(format!("{name}.held"))).expect("cannot hold the file")
            });
            writeln!(out, "HELD").unwrap();
            out.flush().unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while scenario != "leave-child" && !dir.join("fixture-release").exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        "captions" | "captions-hang" | "captions-empty" | "captions-none" => {
            if !skip_download {
                eprintln!("ERROR: fixture: a transcript run asked for the media");
                std::process::exit(3);
            }
            if scenario == "captions-none" {
                writeln!(out, "CLAWSCAPTIONS|[]").unwrap();
                return;
            }
            // `--convert-subs vtt` is the only postprocessor of a transcript run.
            eprintln!("CLAWSPP|started|FFmpegSubtitlesConvertor");
            eprintln!("CLAWSPP|finished|FFmpegSubtitlesConvertor");
            let file = dir.join(format!("{name}.{sub_langs}.vtt"));
            let body = if scenario == "captions-empty" {
                "WEBVTT\n\n"
            } else if auto_subs {
                // YouTube's rolling automatic captions.
                concat!(
                    "WEBVTT\nKind: captions\nLanguage: en\n\n",
                    "00:00:00.320 --> 00:00:02.389 align:start position:0%\n \nhello<00:00:00.640><c> everyone</c>\n\n",
                    "00:00:02.389 --> 00:00:02.399 align:start position:0%\nhello everyone\n \n\n",
                    "00:00:02.399 --> 00:00:05.030 align:start position:0%\nhello everyone\nand<00:00:02.800><c> welcome</c><00:00:03.100><c> back</c>\n\n",
                    "00:00:05.030 --> 00:00:05.040 align:start position:0%\nand welcome back\n \n",
                )
            } else {
                "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n<v Ana>Hello &amp; welcome</v>\n\n00:00:02.000 --> 00:00:03.500\nこれは字幕です 🎬\n"
            };
            std::fs::write(&file, body.as_bytes()).unwrap();
            let size = body.len();
            writeln!(out, "CLAWS|finished|{size}|{size}|NA|NA|NA|NA|NA|NA|{}", file.display()).unwrap();
            if scenario == "captions-hang" {
                out.flush().unwrap();
                loop {
                    std::thread::sleep(Duration::from_secs(3600));
                }
            }
            let escaped = file.display().to_string().replace('\\', "\\\\").replace('"', "\\\"");
            writeln!(out, "CLAWSCAPTIONS|[\"{escaped}\"]").unwrap();
        }
        other => {
            eprintln!("ERROR: unknown scenario {other}");
            std::process::exit(2);
        }
    }
}
