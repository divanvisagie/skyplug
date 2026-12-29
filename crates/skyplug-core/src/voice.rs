//! The recordings of what characters say: finding the file of a response, and the audio in it.
//!
//! They are `sound\voice\<plugin>\<voice type>\<quest>_<topic>_<id>_<number>`, where the plugin is the one that made the response
//! (`INFO`), whichever changes it later, and the number is the response's own. The audio is `.fuz` (lip movements and xWMA in one
//! file), `.xwm` or `.wav`.

use std::collections::HashMap;

use anyhow::{Context, Result, bail, ensure};

use crate::armour::FormKey;
use crate::assets::AssetResolver;

const ROOT: &str = "sound\\voice\\";
const KINDS: [&str; 3] = ["fuz", "xwm", "wav"];

/// Which recording a response has: what its file is named after.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Spoken {
    /// The response's record, or the shared one it borrows from.
    pub line: FormKey,
    pub number: u8,
    /// The file's name up to the id, lower case.
    pub stem: String,
}

impl Spoken {
    pub fn new(line: &FormKey, number: u8, quest: &str, topic: &str) -> Self {
        Spoken { line: line.clone(), number, stem: stem(quest, topic) }
    }
}

/// `quest_topic` where that is at most 26 characters, else the quest cut to 10 and the whole to 26. Worked out from the base game's
/// own recordings (skyvoice, `src/package.py`).
fn stem(quest: &str, topic: &str) -> String {
    let whole = format!("{quest}_{topic}").to_lowercase();
    if whole.chars().count() <= 26 {
        return whole;
    }
    let quest: String = quest.chars().take(10).collect();
    format!("{quest}_{topic}").to_lowercase().chars().take(26).collect()
}

/// A recording that is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    /// Its path in `Data`, for [`AssetResolver::read_asset`].
    pub path: String,
    /// It has the name that goes with its quest and topic. Otherwise only its number matches, and the game may not find it.
    pub named_right: bool,
}

/// All the recordings in one voice.
#[derive(Debug, Default)]
pub struct Voices {
    files: HashMap<(String, u32, u8), Vec<File>>,
}

#[derive(Debug)]
struct File {
    stem: String,
    path: String,
    /// Loose files come first, then the archives from the last one back; in one place the kinds in the order of [`KINDS`].
    order: (usize, usize),
}

impl Voices {
    /// The recordings of the voice type with this editor ID, loose and in archives.
    pub fn of(resolver: &AssetResolver, voice: &str) -> Self {
        let voice = voice.to_lowercase();
        let mut out = Voices::default();
        for plugin in resolver.loose_names(ROOT.trim_end_matches('\\')) {
            let folder = format!("{ROOT}{plugin}\\{voice}");
            for file in resolver.loose_names(&folder) {
                out.add(&plugin, &file, &folder, 0);
            }
        }
        // The last archive wins, so it is looked at first.
        for (i, archive) in resolver.archives().iter().rev().enumerate() {
            for entry in archive.entries() {
                if entry.path.len() < ROOT.len() || !entry.path.is_char_boundary(ROOT.len()) || !entry.path[..ROOT.len()].eq_ignore_ascii_case(ROOT) {
                    continue;
                }
                let mut parts = entry.path[ROOT.len()..].split('\\');
                if let (Some(plugin), Some(of), Some(file), None) = (parts.next(), parts.next(), parts.next(), parts.next()) {
                    if of.eq_ignore_ascii_case(&voice) {
                        let plugin = plugin.to_lowercase();
                        out.add(&plugin, &file.to_lowercase(), &format!("{ROOT}{plugin}\\{voice}"), i + 1);
                    }
                }
            }
        }
        out
    }

    fn add(&mut self, plugin: &str, file: &str, folder: &str, place: usize) {
        let parts = || {
            let (name, kind) = file.rsplit_once('.')?;
            let (name, number) = name.rsplit_once('_')?;
            let (stem, id) = name.rsplit_once('_')?;
            let id = (id.len() == 8).then(|| u32::from_str_radix(id, 16).ok())??;
            Some((stem, id & 0x00FF_FFFF, number.parse().ok()?, KINDS.iter().position(|k| *k == kind)?))
        };
        if let Some((stem, id, number, kind)) = parts() {
            self.files.entry((plugin.to_string(), id, number)).or_default().push(File { stem: stem.to_string(), path: format!("{folder}\\{file}"), order: (place, kind) });
        }
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Which responses have a recording: the response's record as the files' names give it, and the number.
    pub fn recorded(&self) -> impl Iterator<Item = (FormKey, u8)> + '_ {
        self.files.keys().map(|(plugin, id, number)| (FormKey { plugin: plugin.clone(), id: *id }, *number))
    }

    pub fn find(&self, s: &Spoken) -> Option<Recording> {
        let all = self.files.get(&(s.line.plugin.to_lowercase(), s.line.id & 0x00FF_FFFF, s.number))?;
        let best = all.iter().min_by_key(|f| (f.stem != s.stem, f.order))?;
        Some(Recording { path: best.path.clone(), named_right: best.stem == s.stem })
    }
}

/// Audio as it is in the file, still packed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Audio {
    /// A whole xWMA file.
    Xwma(Vec<u8>),
    /// A whole wave file.
    Wave(Vec<u8>),
}

/// The audio of a recording, without the lip movements a `.fuz` has before it.
pub fn audio(bytes: &[u8]) -> Result<Audio> {
    let sound = if bytes.starts_with(b"FUZE") {
        let size = bytes.get(8..12).context("a .fuz file that ends in its header")?;
        let size = u32::from_le_bytes(size.try_into().unwrap()) as usize;
        bytes.get(12..).and_then(|b| b.get(size..)).context("a .fuz file that ends in its lip movements")?
    } else {
        bytes
    };
    ensure!(sound.starts_with(b"RIFF") && sound.len() >= 12, "no audio in the file");
    match &sound[8..12] {
        b"XWMA" => Ok(Audio::Xwma(sound.to_vec())),
        b"WAVE" => Ok(Audio::Wave(sound.to_vec())),
        other => bail!("audio of a kind we don't know: {}", String::from_utf8_lossy(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsa::tests::temp_dir;

    fn spoken(plugin: &str, id: u32, number: u8, quest: &str, topic: &str) -> Spoken {
        Spoken::new(&FormKey { plugin: plugin.into(), id }, number, quest, topic)
    }

    #[test]
    fn names_are_cut_as_the_game_cuts_them() {
        assert_eq!(stem("ARCMaerin", "ARCMaerinHello"), "arcmaerin_arcmaerinhello");
        assert_eq!(stem("DialogueFollower", "DialogueFollowerDismissTopic"), "dialoguefo_dialoguefollowe");
        assert_eq!(stem("ARCMaerinPlaces", "ARCMaeBty"), "arcmaerinplaces_arcmaebty");
    }

    #[test]
    fn loose_files_win_over_archives_and_a_wrong_name_is_told() {
        let dir = temp_dir("voices");
        let at = dir.join("Sound/Voice/My.esp/Sultry");
        std::fs::create_dir_all(&at).unwrap();
        for f in ["q_t_00000801_1.wav", "q_t_00000801_1.lip", "q_t_00000801_2.wav", "q_t_00000801_2.fuz", "other_00000802_1.fuz"] {
            std::fs::write(at.join(f), b"").unwrap();
        }
        let file = |n: &str| (format!("sound\\voice\\my.esp\\{n}"), vec![0u8; 4]);
        let bsa = dir.join("My.bsa");
        crate::bsa::write_archive(&bsa, &[file("sultry\\q_t_00000801_1.fuz"), file("sultry\\q_t_00000803_1.fuz"), file("gruff\\q_t_00000804_1.fuz")]).unwrap();
        let v = Voices::of(&AssetResolver::new(&dir, [bsa]), "SULTRY");
        let find = |id, n| v.find(&spoken("My.esp", id, n, "Q", "T")).map(|r| (r.path.rsplit('\\').next().unwrap().to_string(), r.named_right));
        assert_eq!(v.len(), 4);
        let mut all: Vec<_> = v.recorded().map(|(k, n)| (k.plugin, k.id, n)).collect();
        all.sort();
        assert_eq!(all, [("my.esp".into(), 0x801, 1), ("my.esp".into(), 0x801, 2), ("my.esp".into(), 0x802, 1), ("my.esp".into(), 0x803, 1)]);
        assert_eq!(find(0x801, 1), Some(("q_t_00000801_1.wav".into(), true)), "loose");
        assert_eq!(find(0x801, 2), Some(("q_t_00000801_2.fuz".into(), true)));
        assert_eq!(find(0x802, 1), Some(("other_00000802_1.fuz".into(), false)));
        assert_eq!(find(0x803, 1), Some(("q_t_00000803_1.fuz".into(), true)), "in the archive");
        assert_eq!(find(0x804, 1), None, "another voice's");
    }

    #[test]
    fn the_audio_comes_after_the_lips_and_a_damaged_file_is_an_error() {
        let wave = [&b"RIFF\0\0\0\0XWMA"[..], b"rest"].concat();
        let fuz = |lips: u32| [&b"FUZE\x01\0\0\0"[..], &lips.to_le_bytes(), b"lip", &wave].concat();
        assert_eq!(audio(&fuz(3)).unwrap(), Audio::Xwma(wave.clone()));
        assert_eq!(audio(b"RIFF\0\0\0\0WAVE").unwrap(), Audio::Wave(b"RIFF\0\0\0\0WAVE".to_vec()));
        for bad in [&b""[..], b"FUZE", b"RIFF", b"RIFF\0\0\0\0OTHR", &fuz(2), &fuz(u32::MAX)] {
            assert!(audio(bad).is_err());
        }
    }
}
