//! The composer: one box for text, a link or a file, shown as the front door
//! when nothing is loaded and as a sheet over the reader while something is.

mod view;

pub use view::{box_id, new_button, show_front_door, show_sheet};
pub(crate) use view::{btn_width, button, Btn, Kind};

use std::io::Read;
use std::path::{Path, PathBuf};

/// Words a minute a typical voice reads at.
const WORDS_PER_MIN: f64 = 165.0;
/// How much of a file is read to tell whether it is text.
const SNIFF_BYTES: u64 = 8192;

/// What the box holds, as the composer tells the user before anything is sent.
#[derive(Clone, PartialEq, Debug)]
pub enum Detected {
    Empty,
    Text { minutes: u32 },
    Link,
    File { name: String },
    Files { count: usize },
    Unsupported { name: String },
}

/// True when ear can read the file at `path`: a PDF, or a file whose start
/// is text (no NUL byte, valid UTF-8 apart from a character cut off at the
/// end of what was read). False for a folder or a file that cannot be read.
pub fn can_read(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
        return true;
    }
    let Ok(f) = std::fs::File::open(path) else { return false };
    let mut head = Vec::new();
    if f.take(SNIFF_BYTES).read_to_end(&mut head).is_err() {
        return false;
    }
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(&head) {
        Ok(_) => true,
        // `None` means the bytes ran out mid-character, which the sniff cut.
        Err(e) => e.error_len().is_none(),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// `text` as a path, with a leading `~/` replaced by `home`.
fn expand(text: &str, home: Option<&Path>) -> PathBuf {
    match (text.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(text),
    }
}

fn is_link(t: &str) -> bool {
    (t.starts_with("http://") || t.starts_with("https://")) && !t.chars().any(char::is_whitespace)
}

/// Decides what the box holds: staged files first, then a link, then a
/// path naming a file, else text with its length in minutes.
pub fn detect(
    text: &str,
    staged: &[PathBuf],
    is_file: &dyn Fn(&Path) -> bool,
    readable: &dyn Fn(&Path) -> bool,
    home: Option<&Path>,
) -> Detected {
    let one = |p: &Path| {
        let name = file_name(p);
        if readable(p) {
            Detected::File { name }
        } else {
            Detected::Unsupported { name }
        }
    };
    match staged {
        [] => {}
        [p] => return one(p),
        many => {
            return match many.iter().find(|p| !readable(p)) {
                Some(p) => Detected::Unsupported { name: file_name(p) },
                None => Detected::Files { count: many.len() },
            }
        }
    }
    let t = text.trim();
    if t.is_empty() {
        return Detected::Empty;
    }
    let single = !t.contains(['\n', '\r']);
    if single && is_link(t) {
        return Detected::Link;
    }
    if single {
        let p = expand(t, home);
        if is_file(&p) {
            return one(&p);
        }
    }
    let words = t.split_whitespace().count() as f64;
    Detected::Text { minutes: (words / WORDS_PER_MIN).round() as u32 }
}

/// The words in the pill under the box.
pub fn detected_label(d: &Detected) -> String {
    match d {
        Detected::Empty => String::new(),
        Detected::Text { minutes: 0 } => "Text, under a minute".into(),
        Detected::Text { minutes } => format!("Text, about {minutes} min"),
        Detected::Link => "Link".into(),
        Detected::File { name } => format!("File: {name}"),
        Detected::Files { count } => format!("{count} files"),
        Detected::Unsupported { .. } => "ear can't read that kind of file yet.".into(),
    }
}

/// What Enter does in the box.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum EnterDoes {
    Listen,
    Shelf,
    Newline,
}

/// Ctrl and Shift together save to the shelf, Ctrl alone listens, Shift
/// alone starts a new line. A bare Enter listens while the box holds one
/// line, and starts a new line once it holds more.
pub fn enter_does(text: &str, ctrl: bool, shift: bool) -> EnterDoes {
    match (ctrl, shift) {
        (true, true) => EnterDoes::Shelf,
        (true, false) => EnterDoes::Listen,
        (false, true) => EnterDoes::Newline,
        (false, false) if text.trim().contains('\n') => EnterDoes::Newline,
        (false, false) => EnterDoes::Listen,
    }
}

/// What a submission hands to the engine.
#[derive(Clone, PartialEq, Debug)]
pub enum Payload {
    Text(String),
    /// Paths or a link, in order, as the engine's inputs.
    Inputs(Vec<String>),
}

/// What the person asked the composer for.
#[derive(Clone, PartialEq, Debug)]
pub enum ComposerEvent {
    Listen(Payload),
    Shelf(Payload),
    Paste,
    PickFile,
    Close,
    ContinueLast,
    /// The voices card's button: download the voices.
    DownloadVoices,
}

/// Where downloading the voices stands, as the front door's card shows it.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Setup {
    /// No voices: the card offers the download.
    #[default]
    Needed,
    /// A download this desk started is under way.
    Running,
    /// It ended without voices; the words behind it, for Details.
    Failed(String),
    /// Voices are usable and that was announced: no card.
    Ready,
}

/// How the `ear-cli setup` this desk started ended.
#[derive(Clone, PartialEq, Debug)]
pub enum SetupEnd {
    /// It exited cleanly.
    Succeeded,
    /// It exited with an error, having printed this on stderr.
    Exited(String),
    /// It could not be started at all.
    NotLaunched,
    /// The thread running it stopped before it could say.
    Panicked,
}

impl SetupEnd {
    /// The words behind a failure, for Details, when no voice can speak after it.
    pub fn detail(&self) -> String {
        match self {
            SetupEnd::Succeeded => "Setup finished, but no voice can speak yet.".into(),
            SetupEnd::Exited(stderr) => stderr
                .lines()
                .map(str::trim)
                .rfind(|l| !l.is_empty())
                .unwrap_or(SETUP_SILENT)
                .to_string(),
            SetupEnd::NotLaunched => "ear-cli may be missing".into(),
            SetupEnd::Panicked => SETUP_SILENT.into(),
        }
    }
}

const SETUP_SILENT: &str = "Setup stopped without saying why.";

/// What changed about the voices.
#[derive(Clone, PartialEq, Debug)]
pub enum VoicesNews {
    /// The download this desk started ended; `speaks` is a fresh engine
    /// check made after it ended.
    Ended { end: SetupEnd, speaks: bool },
    /// The poller found voices (someone ran setup in a terminal, say).
    Found,
}

/// What to tell the user about the voices.
#[derive(Clone, PartialEq, Debug)]
pub enum VoicesNotice {
    Ready,
    /// The download failed, with its detail; only when no card shows it.
    Failed(String),
}

/// The one place the voices state is decided. While a download this desk
/// started runs, nothing the poller sees changes it. When it ends, the fresh
/// engine check decides: usable voices are Ready (announced once, unless
/// `announced` says that was done), otherwise Failed. `card` is true when
/// the front door's card is on screen to show a failure itself.
pub fn voices_step(s: &Setup, news: VoicesNews, announced: bool, card: bool) -> (Setup, Option<VoicesNotice>) {
    let ready = || (Setup::Ready, (!announced).then_some(VoicesNotice::Ready));
    match news {
        VoicesNews::Found if *s == Setup::Running => (Setup::Running, None),
        VoicesNews::Found => ready(),
        VoicesNews::Ended { speaks: true, .. } => ready(),
        VoicesNews::Ended { end, speaks: false } => {
            let detail = end.detail();
            let notice = (!card).then(|| VoicesNotice::Failed(detail.clone()));
            (Setup::Failed(detail), notice)
        }
    }
}

/// Most characters of a failure's detail the card shows; the card also cuts
/// it at six lines.
const DETAIL_MAX_CHARS: usize = 480;

/// The failure detail as the card shows it under Details: trimmed, a
/// placeholder when empty, and cut with an ellipsis when very long.
pub fn details_text(detail: &str) -> String {
    let d = detail.trim();
    if d.is_empty() {
        return "No details were given.".into();
    }
    if d.chars().count() <= DETAIL_MAX_CHARS {
        return d.to_string();
    }
    let cut: String = d.chars().take(DETAIL_MAX_CHARS - 1).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// Where the composer puts keyboard focus when it is next drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Focus {
    /// The box, with the caret after what it holds.
    Box,
    /// Listen now, after a file was chosen or dropped.
    Listen,
}

/// The box's contents and whether it is open as a sheet.
#[derive(Default)]
pub struct Composer {
    pub text: String,
    /// Files chosen or dropped; the box then shows their name, not the path.
    pub staged: Vec<PathBuf>,
    pub sheet_open: bool,
    /// What takes keyboard focus the next time the composer is drawn.
    pub(super) focus_wanted: Option<Focus>,
    /// The last detection and what it was made from, so the file system is
    /// asked again only when the box changes.
    seen: Option<(String, Vec<PathBuf>, Detected)>,
}

impl Composer {
    /// Puts chosen or dropped files in the box, in place of what it held.
    pub fn stage(&mut self, paths: Vec<PathBuf>) {
        self.text = match paths.as_slice() {
            [one] => file_name(one),
            _ => String::new(),
        };
        self.staged = paths;
    }

    /// The user edited the box: what they typed replaces any chosen file.
    pub fn typed(&mut self) {
        self.staged.clear();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.staged.clear();
    }

    /// Puts back what a failed submission sent, so it can be fixed and sent
    /// again, but only into an empty box: nothing typed since is lost.
    /// True when it was put back.
    pub fn restore(&mut self, sent: &Payload) -> bool {
        if !self.text.trim().is_empty() || !self.staged.is_empty() {
            return false;
        }
        match sent {
            Payload::Text(text) => self.text = text.clone(),
            Payload::Inputs(inputs) => match inputs.as_slice() {
                [one] if is_link(one) => self.text = one.clone(),
                many => self.stage(many.iter().map(PathBuf::from).collect()),
            },
        }
        true
    }

    /// Opens the sheet with the caret in the box.
    pub fn open_sheet(&mut self) {
        self.sheet_open = true;
        self.focus_box();
    }

    /// Puts the caret in the box the next time it is drawn.
    pub fn focus_box(&mut self) {
        self.focus_wanted = Some(Focus::Box);
    }

    /// Gives Listen now the keyboard focus the next time it is drawn, so
    /// Enter starts it. While Listen now is disabled the box gets it instead.
    pub fn focus_listen(&mut self) {
        self.focus_wanted = Some(Focus::Listen);
    }

    /// What the box holds, asking the file system only when it changed.
    pub(super) fn detected(&mut self, home: Option<&Path>) -> Detected {
        if let Some((text, staged, d)) = &self.seen {
            if *text == self.text && *staged == self.staged {
                return d.clone();
            }
        }
        let d = detect(&self.text, &self.staged, &|p| p.is_file(), &can_read, home);
        self.seen = Some((self.text.clone(), self.staged.clone(), d.clone()));
        d
    }

    /// What to send, or `None` while there is nothing ear can read.
    pub fn payload(&self, home: Option<&Path>) -> Option<Payload> {
        let d = detect(&self.text, &self.staged, &|p| p.is_file(), &can_read, home);
        let paths = || self.staged.iter().map(|p| p.display().to_string()).collect();
        match &d {
            Detected::Empty | Detected::Unsupported { .. } => None,
            Detected::Files { .. } => Some(Payload::Inputs(paths())),
            Detected::File { .. } if !self.staged.is_empty() => Some(Payload::Inputs(paths())),
            Detected::File { .. } => {
                let p = expand(self.text.trim(), home);
                Some(Payload::Inputs(vec![p.display().to_string()]))
            }
            Detected::Link => Some(Payload::Inputs(vec![self.text.trim().to_string()])),
            Detected::Text { .. } => Some(Payload::Text(self.text.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn d(text: &str, staged: &[&str]) -> Detected {
        let staged: Vec<PathBuf> = staged.iter().map(PathBuf::from).collect();
        let is_file = |p: &Path| matches!(p.to_str().unwrap(),
            "/home/u/a.pdf" | "/home/u/notes.md" | "/home/u/photo.png" | "/abs/b.txt");
        let readable = |p: &Path| !p.to_str().unwrap().ends_with(".png");
        detect(text, &staged, &is_file, &readable, Some(Path::new("/home/u")))
    }

    #[test]
    fn detects_what_the_box_holds() {
        assert_eq!(d("", &[]), Detected::Empty);
        assert_eq!(d("   \n \t", &[]), Detected::Empty);
        assert_eq!(d("https://example.org/a?b=1", &[]), Detected::Link);
        assert_eq!(d("  https://example.org/a  ", &[]), Detected::Link);
        assert!(matches!(d("https://example.org/a and more words", &[]), Detected::Text { .. }));
        assert_eq!(d("~/a.pdf", &[]), Detected::File { name: "a.pdf".into() });
        assert_eq!(d("/abs/b.txt", &[]), Detected::File { name: "b.txt".into() });
        assert_eq!(d("~/photo.png", &[]), Detected::Unsupported { name: "photo.png".into() });
        assert!(matches!(d("/no/such/file.pdf", &[]), Detected::Text { .. }), "a missing file is just text");
        assert!(matches!(d("/home/u", &[]), Detected::Text { .. }), "a folder is just text");
        assert_eq!(d("ignored", &["/home/u/notes.md"]), Detected::File { name: "notes.md".into() });
        assert_eq!(d("", &["/home/u/a.pdf", "/home/u/notes.md"]), Detected::Files { count: 2 });
        assert_eq!(d("", &["/home/u/a.pdf", "/home/u/photo.png"]), Detected::Unsupported { name: "photo.png".into() });
    }

    #[test]
    fn text_length_becomes_minutes() {
        let words = |n: usize| vec!["word"; n].join(" ");
        assert_eq!(d(&words(40), &[]), Detected::Text { minutes: 0 });
        assert_eq!(d(&words(165), &[]), Detected::Text { minutes: 1 });
        assert_eq!(d(&words(500), &[]), Detected::Text { minutes: 3 });
        assert_eq!(detected_label(&Detected::Text { minutes: 0 }), "Text, under a minute");
        assert_eq!(detected_label(&Detected::Text { minutes: 3 }), "Text, about 3 min");
        assert_eq!(detected_label(&Detected::File { name: "a.pdf".into() }), "File: a.pdf");
        assert_eq!(detected_label(&Detected::Files { count: 3 }), "3 files");
        assert_eq!(detected_label(&Detected::Empty), "");
    }

    #[test]
    fn enter_rules() {
        use EnterDoes::*;
        assert_eq!(enter_does("one line", false, false), Listen);
        assert_eq!(enter_does("two\nlines", false, false), Newline);
        assert_eq!(enter_does("two\nlines", true, false), Listen);
        assert_eq!(enter_does("one line", false, true), Newline);
        assert_eq!(enter_does("anything", true, true), Shelf);
    }

    #[test]
    fn the_box_holds_one_thing_and_the_newer_input_wins() {
        let mut c = Composer::default();
        c.text = "some typed words".into();
        c.stage(vec![PathBuf::from("/home/u/a.pdf")]);
        assert_eq!(c.text, "a.pdf");
        assert_eq!(c.staged.len(), 1);
        c.text.push('x');
        c.typed();
        assert!(c.staged.is_empty(), "typing after choosing a file drops the file");
        c.stage(vec![PathBuf::from("/x/1.md"), PathBuf::from("/x/2.md")]);
        assert_eq!(c.text, "");
        c.clear();
        assert!(c.text.is_empty() && c.staged.is_empty());
    }

    #[test]
    fn a_failed_submission_comes_back_only_into_an_empty_box() {
        let mut c = Composer::default();
        assert!(c.restore(&Payload::Inputs(vec!["https://example.org/a".into()])));
        assert_eq!(c.text, "https://example.org/a");
        assert!(c.staged.is_empty());

        let mut c = Composer::default();
        assert!(c.restore(&Payload::Inputs(vec!["/x/1.md".into(), "/x/2.md".into()])));
        assert_eq!(c.staged, vec![PathBuf::from("/x/1.md"), PathBuf::from("/x/2.md")]);

        let mut c = Composer::default();
        assert!(c.restore(&Payload::Inputs(vec!["/x/a.pdf".into()])));
        assert_eq!((c.text.as_str(), c.staged.len()), ("a.pdf", 1));

        let mut c = Composer::default();
        assert!(c.restore(&Payload::Text("words".into())));
        assert_eq!(c.text, "words");

        // something typed since stays
        let mut c = Composer { text: "newer".into(), ..Composer::default() };
        assert!(!c.restore(&Payload::Text("older".into())));
        assert_eq!(c.text, "newer");
        let mut c = Composer::default();
        c.stage(vec![PathBuf::from("/x/b.md")]);
        assert!(!c.restore(&Payload::Text("older".into())));
        assert_eq!(c.staged, vec![PathBuf::from("/x/b.md")]);
    }

    #[test]
    fn setup_end_details() {
        assert_eq!(SetupEnd::Exited("downloading\nerror: connection refused\n\n".into()).detail(), "error: connection refused");
        assert_eq!(SetupEnd::Exited("  \n".into()).detail(), "Setup stopped without saying why.");
        assert_eq!(SetupEnd::NotLaunched.detail(), "ear-cli may be missing");
        assert_eq!(SetupEnd::Panicked.detail(), "Setup stopped without saying why.");
        assert_eq!(SetupEnd::Succeeded.detail(), "Setup finished, but no voice can speak yet.");
    }

    #[test]
    fn voices_state_has_one_owner() {
        use Setup::*;
        let ended = |end: SetupEnd, speaks| VoicesNews::Ended { end, speaks };
        let fail = |d: &str| Some(VoicesNotice::Failed(d.into()));
        let cases: Vec<(&str, Setup, VoicesNews, bool, bool, Setup, Option<VoicesNotice>)> = vec![
            // the poller sees voices mid-download: nothing changes, nothing is said
            ("found while running", Running, VoicesNews::Found, false, true, Running, None),
            // ... then the download succeeds: Ready, said once
            ("success after that", Running, ended(SetupEnd::Succeeded, true), false, true, Ready, Some(VoicesNotice::Ready)),
            // ... or it fails but the voices work: Ready, no failure said
            ("failure, voices work", Running, ended(SetupEnd::Exited("boom".into()), true), false, false, Ready, Some(VoicesNotice::Ready)),
            // already announced: never twice
            ("success, announced", Running, ended(SetupEnd::Succeeded, true), true, true, Ready, None),
            ("found, announced", Ready, VoicesNews::Found, true, true, Ready, None),
            // voices from outside, no download running: announced once
            ("found from outside", Needed, VoicesNews::Found, false, true, Ready, Some(VoicesNotice::Ready)),
            ("found after a failure", Failed("x".into()), VoicesNews::Found, false, true, Ready, Some(VoicesNotice::Ready)),
            // no voice can speak: Failed; a notice only when no card shows it
            ("failure on the door", Running, ended(SetupEnd::Exited("e\nlast".into()), false), false, true, Failed("last".into()), None),
            ("failure in the reader", Running, ended(SetupEnd::Exited("e\nlast".into()), false), false, false, Failed("last".into()), fail("last")),
            ("clean exit, no voice", Running, ended(SetupEnd::Succeeded, false), false, false,
                Failed("Setup finished, but no voice can speak yet.".into()), fail("Setup finished, but no voice can speak yet.")),
            ("not launched", Running, ended(SetupEnd::NotLaunched, false), false, true, Failed("ear-cli may be missing".into()), None),
            ("panicked", Running, ended(SetupEnd::Panicked, false), false, true, Failed("Setup stopped without saying why.".into()), None),
        ];
        for (name, s, news, announced, card, want_s, want_n) in cases {
            assert_eq!(voices_step(&s, news, announced, card), (want_s, want_n), "{name}");
        }
    }

    #[test]
    fn failure_details_are_trimmed_filled_and_cut() {
        assert_eq!(details_text("  connection refused \n"), "connection refused");
        assert_eq!(details_text(" \n "), "No details were given.");
        let long = "x".repeat(2000);
        let shown = details_text(&long);
        assert_eq!(shown.chars().count(), DETAIL_MAX_CHARS);
        assert!(shown.ends_with('\u{2026}'));
        let exact = "y".repeat(DETAIL_MAX_CHARS);
        assert_eq!(details_text(&exact), exact);
    }

    #[test]
    fn can_read_sniffs_content() {
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str, bytes: &[u8]| { let f = dir.path().join(n); std::fs::write(&f, bytes).unwrap(); f };
        assert!(can_read(&p("a.txt", b"plain words")));
        assert!(can_read(&p("noext", "caf\u{e9} na\u{ef}ve".as_bytes())));
        assert!(can_read(&p("scan.PDF", b"%PDF-1.7 \x00\x01")));
        assert!(!can_read(&p("img.png", b"\x89PNG\r\n\x1a\n\x00\x00")));
        assert!(!can_read(&p("bad.txt", b"\xff\xfe\xfd")));
        assert!(!can_read(dir.path()));
        assert!(!can_read(&dir.path().join("missing")));
    }
}
