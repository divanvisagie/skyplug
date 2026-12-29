//! What the load order's characters have to say: the topics (`DIAL`), the responses in them (`INFO`), the branches that put a topic in
//! front of the player (`DLBR`) and the quests it all belongs to (`QUST`).
//!
//! Nothing in a plugin lists a character's dialogue. Every response has conditions, and whoever passes them can say it. So
//! [`DialogueCatalog::of`] works the conditions out as far as the records say ([`Fit`]): who the character is, their voice, race, sex,
//! class and factions. What changes in play (a quest's stage, the time) is left open and told in words.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};

use crate::GamePaths;
use crate::armour::{FormKey, parse_strings};
use crate::assets::AssetResolver;
use crate::conditions::{self as cond, Condition, Names, On, Said};
use crate::voice::{Recording, Spoken, Voices};
use crate::records::{PluginFile, Record, Sub, decode_text};

/// The faction the game puts whoever follows the player in.
const FOLLOWING: u32 = 0x05C84E;
/// A record its plugin deletes.
const DELETED: u32 = 0x20;
const MAX_DEPTH: usize = 16;

/// How a response comes to be the character's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Fit {
    /// Its conditions name them, themselves or as the only one a quest's alias can be.
    Named,
    /// It is for their voice, faction, race or class.
    Kind,
    /// Nothing in it says for whom it is.
    Anyone,
    /// Only once they are in a faction, or picked by a quest, that their record doesn't have them in.
    Role,
}

/// What a response depends on, for telling them apart at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mark {
    Relationship,
    Following,
    NotFollowing,
    Quest,
    Chance,
    /// Whether the player is a man or a woman.
    PlayerSex,
    /// The hour, the place or the weather.
    Where,
}

/// A response: what the character says, and when.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub key: FormKey,
    /// The plugin whose version of it the load order ends up with.
    pub plugin: String,
    /// The topic it is in, as a position in [`NpcDialogue::topics`].
    pub topic: usize,
    /// What is said, one after another.
    pub says: Vec<String>,
    /// The recordings that go with it, in the same order; see [`crate::voice`].
    pub spoken: Vec<Spoken>,
    /// What the player says to get this one, where it isn't the topic's.
    pub prompt: Option<String>,
    /// The topics the player can go on to that this character has something to say in.
    pub links: Vec<usize>,
    /// How many it goes on to that they have nothing to say in.
    pub dead_links: usize,
    /// What is said if the player walks away.
    pub walk_away: Option<usize>,
    pub conditions: Vec<Said>,
    pub fit: Fit,
    /// The factions and aliases of [`Fit::Role`].
    pub roles: Vec<String>,
    pub marks: Vec<Mark>,
    /// Ends the conversation.
    pub goodbye: bool,
    /// One of several, picked by chance.
    pub random: bool,
    pub once: bool,
    /// Goes on to the next topic by itself.
    pub continues: bool,
    /// A script runs with it.
    pub script: bool,
}

/// How a topic comes up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Start {
    /// The player can open with it.
    Opening,
    /// The player can open with it, and it takes the place of the others while it can be said.
    Blocking,
    /// An order to a follower.
    Order,
    /// From another response, or by something we can't see (a script).
    Inside,
    /// The character says it by themselves: hellos, goodbyes, in combat, in a scene.
    Unprompted,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Topic {
    pub key: FormKey,
    pub editor_id: String,
    pub plugin: String,
    /// What the player says.
    pub prompt: Option<String>,
    pub start: Start,
    /// What the game calls the kind: Hello, Goodbye, Custom.
    pub kind: String,
    pub quest: Option<Quest>,
    /// Which topic goes first in the player's list; the highest does.
    pub priority: f32,
    /// Positions in [`NpcDialogue::lines`], in the order the game tries them.
    pub lines: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Quest {
    pub editor_id: String,
    pub name: Option<String>,
    pub priority: u8,
    /// Runs from the start of a game; the others' lines wait for the quest.
    pub from_the_start: bool,
    /// What has to be so for any line of the quest.
    pub conditions: Vec<Said>,
}

/// A character's dialogue.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NpcDialogue {
    pub name: String,
    pub voice: Option<String>,
    pub topics: Vec<Topic>,
    pub lines: Vec<Line>,
}

/// A recording in a voice and what is said in it, whoever may say it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub line: FormKey,
    /// Which of the line's responses it is.
    pub number: u8,
    /// `None` if the load order has no words for it: the line is gone, or was never given any.
    pub says: Option<String>,
    /// What the player says to get it.
    pub prompt: Option<String>,
    /// Editor IDs; empty where there are none.
    pub topic: String,
    pub quest: String,
    pub file: Recording,
}

#[derive(Debug, Default, Clone)]
struct RawTopic {
    editor_id: String,
    plugin: String,
    prompt: Option<String>,
    quest: Option<FormKey>,
    category: u8,
    kind: [u8; 4],
    priority: f32,
}

#[derive(Debug, Clone)]
struct RawLine {
    plugin: String,
    topic: FormKey,
    says: Vec<String>,
    /// The number of each response, also of those without a text, and which of `says` is its.
    numbers: Vec<(u8, Option<usize>)>,
    prompt: Option<String>,
    links: Vec<FormKey>,
    walk_away: Option<FormKey>,
    shared: Option<FormKey>,
    speaker: Option<FormKey>,
    before: Option<FormKey>,
    flags: u16,
    script: bool,
    conditions: Vec<Condition>,
}

#[derive(Debug, Default, Clone)]
struct RawQuest {
    editor_id: String,
    name: Option<String>,
    priority: u8,
    flags: u16,
    conditions: Vec<Condition>,
    aliases: HashMap<i32, Alias>,
}

#[derive(Debug, Default, Clone)]
struct Alias {
    name: String,
    /// The one character it can be: by base, or as somebody placed in the world.
    base: Option<FormKey>,
    placed: Option<FormKey>,
}

#[derive(Debug, Default, Clone)]
struct Person {
    name: String,
    template: Option<FormKey>,
    template_flags: u16,
    female: bool,
    voice: Option<FormKey>,
    race: Option<FormKey>,
    class: Option<FormKey>,
    factions: Vec<FormKey>,
}

const USE_TRAITS: u16 = 0x1;
const USE_STATS: u16 = 0x2;
const USE_FACTIONS: u16 = 0x4;

/// Everything of the load order that has to do with who says what.
#[derive(Debug, Default)]
pub struct DialogueCatalog {
    topics: HashMap<FormKey, RawTopic>,
    lines: HashMap<FormKey, RawLine>,
    /// The lines in the order first seen.
    order: Vec<FormKey>,
    /// By the topic they start with: whether it is an order to a follower, and the flags.
    branches: HashMap<FormKey, (u32, u32)>,
    quests: HashMap<FormKey, RawQuest>,
    people: HashMap<FormKey, Person>,
    lists: HashMap<FormKey, Vec<FormKey>>,
    children: HashSet<FormKey>,
    /// The alias that says a topic in a scene.
    scenes: HashMap<FormKey, i32>,
    /// Who is placed in the world, by the placed one.
    placed: HashMap<FormKey, FormKey>,
    /// What records the conditions speak of are called.
    names: HashMap<FormKey, String>,
    problems: Vec<String>,
}

/// The records a condition can speak of that only need a name.
const NAMED: [&[u8; 4]; 37] = [
    b"VTYP", b"FACT", b"KYWD", b"LCTN", b"LCRT", b"GLOB", b"CLAS", b"PERK", b"SPEL", b"MGEF", b"SHOU", b"PACK", b"ASTP", b"WTHR", b"REGN", b"ENCH",
    b"ARMO", b"WEAP", b"AMMO", b"MISC", b"BOOK", b"ALCH", b"INGR", b"KEYM", b"SCRL", b"SLGM", b"ACTI", b"TACT", b"FURN", b"CONT", b"DOOR", b"FLOR", b"LVLI", b"EQUP", b"ECZN", b"IDLE", b"TREE",
];

/// The names whose in-game form helps: for the rest the editor ID says more.
const IN_GAME: [&[u8; 4]; 18] = [
    b"LCTN", b"SPEL", b"SHOU", b"PERK", b"ARMO", b"WEAP", b"AMMO", b"MISC", b"BOOK", b"ALCH", b"INGR", b"KEYM", b"SCRL", b"SLGM", b"CONT", b"FURN", b"FLOR", b"TREE",
];

/// A plugin's texts: written in it, or in its two string tables.
struct Texts {
    localized: bool,
    short: HashMap<u32, String>,
    said: HashMap<u32, String>,
}

impl Texts {
    fn of(plugin: &PluginFile, resolver: Option<&AssetResolver>) -> Self {
        let stem = plugin.name.rsplit_once('.').map_or(plugin.name.as_str(), |(s, _)| s);
        let read = |ext: &str| resolver.filter(|_| plugin.is_localized()).and_then(|r| r.read_asset(&format!("strings/{stem}_english.{ext}")).ok().flatten());
        Texts {
            localized: plugin.is_localized(),
            short: read("strings").and_then(|b| parse_strings(&b)).unwrap_or_default(),
            said: read("ilstrings").and_then(|b| parse_sized_strings(&b)).unwrap_or_default(),
        }
    }

    /// `None` for a text that is empty, or not in the table.
    fn get(&self, s: &Sub, said: bool) -> Option<String> {
        let text = if self.localized { if said { &self.said } else { &self.short }.get(&s.u32()?)?.clone() } else { s.string() };
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!text.is_empty()).then_some(text)
    }
}

/// An `.ilstrings` table: as `.strings`, with each text's length before it.
fn parse_sized_strings(b: &[u8]) -> Option<HashMap<u32, String>> {
    let u32_at = |o: usize| Some(u32::from_le_bytes(b.get(o..o.checked_add(4)?)?.try_into().ok()?) as usize);
    let count = u32_at(0)?;
    let start = count.checked_mul(8)?.checked_add(8)?;
    let mut out = HashMap::with_capacity(count.min(b.len() / 8));
    for i in 0..count {
        let at = start.checked_add(u32_at(12 + i * 8)?)?;
        let text = b.get(at + 4..(at + 4).checked_add(u32_at(at)?)?)?;
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        out.insert(u32_at(8 + i * 8)? as u32, decode_text(&text[..end]));
    }
    Some(out)
}

fn key_of(plugin: &PluginFile, form: u32) -> FormKey {
    let (plugin, id) = plugin.resolve(form);
    FormKey { plugin, id }
}

/// The record a subrecord names, if it names one.
fn form_of(plugin: &PluginFile, s: &Sub) -> Option<FormKey> {
    s.u32().filter(|f| *f != 0).map(|f| key_of(plugin, f))
}

impl DialogueCatalog {
    /// Read `plugins`, given in load order. Texts kept in string tables are read through `resolver`, in English.
    pub fn new(plugins: &[PluginFile], resolver: Option<&AssetResolver>) -> Self {
        let mut c = DialogueCatalog::default();
        for plugin in plugins {
            if let Err(e) = c.take(plugin, resolver) {
                c.problems.push(format!("{}: {e:#}", plugin.name));
            }
        }
        c
    }

    /// Of an install's enabled plugins, in load order.
    pub fn for_game(paths: &GamePaths, resolver: Option<&AssetResolver>) -> Result<Self> {
        let mut enabled: Vec<_> = paths.plugin_status()?.into_iter().filter(|p| p.state == crate::plugins::State::Enabled).collect();
        enabled.sort_by_key(|p| p.load_order);
        let (mut plugins, mut problems) = (Vec::new(), Vec::new());
        for p in enabled {
            match PluginFile::open(paths.data_dir.join(&p.name)) {
                Ok(file) => plugins.push(file),
                Err(e) => problems.push(format!("{}: {e:#}", p.name)),
            }
        }
        let mut c = Self::new(&plugins, resolver);
        problems.append(&mut c.problems);
        c.problems = problems;
        Ok(c)
    }

    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    fn take(&mut self, plugin: &PluginFile, resolver: Option<&AssetResolver>) -> Result<()> {
        let texts = Texts::of(plugin, resolver);
        for label in [b"QUST", b"DLBR", b"NPC_", b"RACE", b"FLST", b"SCEN"].into_iter().chain(NAMED) {
            if !plugin.has_group(label) {
                continue;
            }
            let list = plugin.records(label)?;
            self.problems.extend(list.problems.iter().map(|p| format!("{}: {p}", plugin.name)));
            for r in &list.records {
                self.take_record(plugin, &texts, label, r);
            }
        }
        let problems = plugin.records_within(b"DIAL", &[b"DIAL", b"INFO"], |parent, r| {
            let key = key_of(plugin, r.form_id);
            if &r.kind == b"DIAL" {
                self.topics.insert(key, read_topic(plugin, &texts, &r));
            } else if r.flags & DELETED != 0 {
                self.lines.remove(&key);
            } else if self.lines.insert(key.clone(), read_line(plugin, &texts, &r, key_of(plugin, parent))).is_none() {
                self.order.push(key);
            }
        })?;
        self.problems.extend(problems.iter().map(|p| format!("{}: {p}", plugin.name)));
        for label in [b"CELL", b"WRLD"] {
            if !plugin.has_group(label) {
                continue;
            }
            plugin.records_within(label, &[b"ACHR", b"CELL", b"WRLD"], |_, r| {
                let key = key_of(plugin, r.form_id);
                if &r.kind == b"ACHR" {
                    if let Some(base) = r.subrecords().find(|s| s.is(b"NAME")).and_then(|s| form_of(plugin, &s)) {
                        self.placed.insert(key, base);
                    }
                } else {
                    self.name(key, &texts, &r, true);
                }
            })?;
        }
        Ok(())
    }

    fn name(&mut self, key: FormKey, texts: &Texts, r: &Record, in_game: bool) {
        let own = r.subrecords().find(|s| s.is(b"FULL")).filter(|_| in_game).and_then(|s| texts.get(&s, false));
        if let Some(name) = own.or_else(|| r.editor_id()).filter(|n| !n.is_empty()) {
            self.names.insert(key, name);
        }
    }

    fn take_record(&mut self, plugin: &PluginFile, texts: &Texts, label: &[u8; 4], r: &Record) {
        let key = key_of(plugin, r.form_id);
        match label {
            b"QUST" => {
                self.quests.insert(key, read_quest(plugin, texts, r));
            }
            b"DLBR" => {
                let (mut kind, mut flags, mut start) = (0, 0, None);
                for s in r.subrecords() {
                    match &s.kind {
                        b"TNAM" => kind = s.u32().unwrap_or(0),
                        b"DNAM" => flags = s.u32().unwrap_or(0),
                        b"SNAM" => start = form_of(plugin, &s),
                        _ => {}
                    }
                }
                if let Some(start) = start {
                    self.branches.insert(start, (kind, flags));
                }
            }
            b"NPC_" => {
                self.people.insert(key, read_person(plugin, texts, r));
            }
            b"RACE" => {
                if r.subrecords().any(|s| s.is(b"DATA") && s.data.len() >= 36 && s.data[32] & 4 != 0) {
                    self.children.insert(key.clone());
                }
                self.name(key, texts, r, false);
            }
            b"FLST" => {
                self.lists.insert(key.clone(), r.subrecords().filter(|s| s.is(b"LNAM")).filter_map(|s| form_of(plugin, &s)).collect());
                self.name(key, texts, r, false);
            }
            b"SCEN" => {
                // An action: its kind (`ANAM`, 0 is somebody speaking), whose, and the topic.
                let (mut speaks, mut alias) = (false, None);
                for s in r.subrecords() {
                    match &s.kind {
                        b"ANAM" => (speaks, alias) = (s.data.first() == Some(&0), None),
                        b"ALID" if s.data.len() >= 4 => alias = s.u32().map(|n| n as i32),
                        b"DATA" if speaks => {
                            if let Some((topic, alias)) = form_of(plugin, &s).zip(alias) {
                                self.scenes.insert(topic, alias);
                            }
                        }
                        _ => {}
                    }
                }
                self.name(key, texts, r, false);
            }
            _ => self.name(key, texts, r, IN_GAME.contains(&label)),
        }
    }

    /// Everything a character could say, as far as their record and the conditions tell.
    pub fn of(&self, npc: &FormKey) -> Result<NpcDialogue> {
        let own = self.people.get(npc).context("no such character in the load order")?;
        let (traits, stats, factions) = (self.behind(own, USE_TRAITS), self.behind(own, USE_STATS), self.behind(own, USE_FACTIONS));
        let who = Who { key: npc, traits, class: stats.class.as_ref(), factions: &factions.factions, catalog: self };

        let mut found: HashMap<&FormKey, Vec<(&FormKey, &RawLine, Judged)>> = HashMap::new();
        for key in &self.order {
            let Some(line) = self.lines.get(key) else { continue };
            // A shared line (`IDAT`) is only a recording for others to use.
            let Some(topic) = self.topics.get(&line.topic).filter(|t| &t.kind != b"IDAT") else { continue };
            let quest = topic.quest.as_ref().and_then(|q| self.quests.get(q));
            let actor = (&topic.kind == b"SCEN").then(|| self.scenes.get(&line.topic).copied().unwrap_or(-1));
            if let Some(judged) = who.judge(line, quest, actor) {
                found.entry(&line.topic).or_default().push((key, line, judged));
            }
        }
        self.pass_on(&mut found);
        // By quest, then as the game orders the player's list, so the same comes out every time.
        let mut keys: Vec<&FormKey> = found.keys().copied().collect();
        keys.sort_by(|a, b| {
            let (x, y) = (&self.topics[*a], &self.topics[*b]);
            y.priority.total_cmp(&x.priority).then_with(|| (&x.quest.as_ref().map(|q| (&q.plugin, q.id)), &a.plugin, a.id).cmp(&(&y.quest.as_ref().map(|q| (&q.plugin, q.id)), &b.plugin, b.id)))
        });
        let place: HashMap<&FormKey, usize> = keys.iter().enumerate().map(|(i, k)| (*k, i)).collect();
        let name = if own.name.is_empty() { "the character".to_string() } else { own.name.clone() };
        let mut out = NpcDialogue { voice: traits.voice.as_ref().and_then(|v| self.names.get(v).cloned()), name: name.clone(), ..NpcDialogue::default() };
        for (at, key) in keys.iter().enumerate() {
            let raw = &self.topics[*key];
            let quest = raw.quest.as_ref().and_then(|q| self.quests.get(q));
            let words = Words { catalog: self, quest };
            let start = self.start(key);
            let mut topic = Topic {
                key: (*key).clone(),
                editor_id: raw.editor_id.clone(),
                plugin: raw.plugin.clone(),
                prompt: raw.prompt.clone(),
                start,
                kind: kind_name(&raw.kind),
                quest: quest.map(|q| Quest {
                    editor_id: q.editor_id.clone(),
                    name: q.name.clone(),
                    priority: q.priority,
                    from_the_start: q.flags & 1 != 0,
                    conditions: q.conditions.iter().map(|c| c.say(&words, &name)).collect(),
                }),
                priority: raw.priority,
                lines: Vec::new(),
            };
            for (key, line, judged) in in_order(found.remove(*key).unwrap_or_default()) {
                let links: Vec<usize> = line.links.iter().filter_map(|l| place.get(l).copied()).collect();
                // The words, and with them the recordings, can be another line's.
                let (from, words_of) = match line.shared.as_ref().and_then(|s| self.lines.get_key_value(s)) {
                    Some(shared) if line.says.is_empty() => shared,
                    _ => (key, line),
                };
                let its_topic = self.topics.get(&words_of.topic);
                let its_quest = its_topic.and_then(|t| self.quests.get(t.quest.as_ref()?)).map_or("", |q| &q.editor_id);
                let its_topic = its_topic.map_or("", |t| &t.editor_id);
                topic.lines.push(out.lines.len());
                out.lines.push(Line {
                    key: key.clone(),
                    plugin: line.plugin.clone(),
                    topic: at,
                    says: words_of.says.clone(),
                    spoken: words_of.numbers.iter().map(|(n, _)| Spoken::new(from, *n, its_quest, its_topic)).collect(),
                    prompt: line.prompt.clone().filter(|p| topic.prompt.as_ref() != Some(p)),
                    dead_links: line.links.len() - links.len(),
                    links,
                    walk_away: line.walk_away.as_ref().and_then(|w| place.get(w).copied()),
                    conditions: line.conditions.iter().map(|c| c.say(&words, &name)).collect(),
                    fit: judged.fit,
                    roles: judged.roles.iter().map(|r| r.say(&words)).collect(),
                    marks: marks(line),
                    goodbye: line.flags & 0x1 != 0,
                    random: line.flags & 0x2 != 0,
                    once: line.flags & 0x4 != 0,
                    continues: line.flags & 0x40 != 0,
                    script: line.script,
                });
            }
            out.topics.push(topic);
        }
        Ok(out)
    }

    /// All the recordings there are in a voice, by their words; after them the noises, "(Laughing)", and last those without any.
    pub fn recorded(&self, voices: &Voices) -> Vec<Recorded> {
        let of = |(key, number): (FormKey, u8)| {
            let line = self.lines.get(&key);
            let topic = line.and_then(|l| self.topics.get(&l.topic));
            let quest = topic.and_then(|t| self.quests.get(t.quest.as_ref()?)).map_or("", |q| &q.editor_id);
            let editor_id = topic.map_or("", |t| &t.editor_id);
            let says = line.and_then(|l| l.numbers.iter().find(|(n, _)| *n == number)?.1.map(|i| l.says[i].clone()));
            Some(Recorded {
                file: voices.find(&Spoken::new(&key, number, quest, editor_id))?,
                prompt: line.and_then(|l| l.prompt.clone()).or_else(|| topic?.prompt.clone()),
                topic: editor_id.to_string(),
                quest: quest.to_string(),
                line: key,
                number,
                says,
            })
        };
        let mut out: Vec<Recorded> = voices.recorded().filter_map(of).collect();
        let words = |s: &str| (s.starts_with('('), s.trim_start_matches(|c: char| !c.is_alphanumeric()).to_lowercase());
        out.sort_by_cached_key(|r| (r.says.is_none(), r.says.as_deref().map(words), r.line.plugin.clone(), r.line.id, r.number));
        out
    }

    /// How a topic comes up.
    fn start(&self, key: &FormKey) -> Start {
        let raw = &self.topics[key];
        match self.branches.get(key) {
            _ if &raw.kind != b"CUST" || raw.category > 1 => Start::Unprompted,
            Some((1, _)) => Start::Order,
            Some((_, flags)) if flags & 2 != 0 => Start::Blocking,
            Some((_, flags)) if flags & 1 != 0 => Start::Opening,
            _ => Start::Inside,
        }
    }

    /// A line further in that says nothing about whose it is belongs to whoever says what leads to it.
    fn pass_on(&self, found: &mut HashMap<&FormKey, Vec<(&FormKey, &RawLine, Judged)>>) {
        let open: HashSet<&FormKey> = found.keys().copied().filter(|k| self.start(k) == Start::Inside).collect();
        let mut best: HashMap<&FormKey, Fit> = HashMap::new();
        for fit in [Fit::Named, Fit::Kind, Fit::Anyone, Fit::Role] {
            let mut next: Vec<&FormKey> = Vec::new();
            for (topic, lines) in found.iter() {
                for (_, line, _) in lines.iter().filter(|(_, _, j)| j.fit == fit && !(fit == Fit::Anyone && open.contains(topic))) {
                    next.extend(line.links.iter().chain(&line.walk_away));
                }
            }
            while let Some(topic) = next.pop() {
                if !open.contains(topic) || best.contains_key(topic) {
                    continue;
                }
                best.insert(topic, fit);
                for (_, line, _) in found[topic].iter().filter(|(_, _, j)| j.fit == Fit::Anyone) {
                    next.extend(line.links.iter().chain(&line.walk_away));
                }
            }
        }
        for (topic, lines) in found.iter_mut().filter(|(t, _)| open.contains(*t)) {
            for (_, _, judged) in lines.iter_mut().filter(|(_, _, j)| j.fit == Fit::Anyone) {
                match best.get(topic) {
                    Some(fit) => judged.fit = *fit,
                    None => (judged.fit, judged.roles) = (Fit::Role, vec![Role::Script]),
                }
                if judged.fit == Fit::Role && judged.roles.is_empty() {
                    judged.roles.push(Role::Before);
                }
            }
        }
    }

    /// The record that says this about a character: their own, or the template's.
    fn behind<'a>(&'a self, own: &'a Person, flag: u16) -> &'a Person {
        let mut p = own;
        for _ in 0..MAX_DEPTH {
            match p.template.as_ref().filter(|_| p.template_flags & flag != 0).and_then(|t| self.people.get(t)) {
                Some(next) => p = next,
                None => break,
            }
        }
        p
    }

    /// Whether a list has it, itself or in a list inside.
    fn lists(&self, list: &FormKey, what: &FormKey, depth: usize) -> bool {
        depth < MAX_DEPTH && self.lists.get(list).is_some_and(|l| l.iter().any(|i| i == what || self.lists(i, what, depth + 1)))
    }
}

/// A line's `PNAM` says which one it comes right after. Without it (or with one that isn't here) it stays where the files have it.
fn in_order<'a>(lines: Vec<(&'a FormKey, &'a RawLine, Judged)>) -> Vec<(&'a FormKey, &'a RawLine, Judged)> {
    let mut out: Vec<(&FormKey, &RawLine, Judged)> = Vec::with_capacity(lines.len());
    let mut last: HashMap<&FormKey, usize> = HashMap::new();
    for l in lines {
        // Right after the one before it, but only where another plugin put it in: within one plugin the order is right already.
        let after = l.1.before.as_ref().filter(|b| b.plugin != l.0.plugin).and_then(|b| last.get(b).copied());
        match after {
            Some(i) => {
                out.insert(i + 1, l);
                last = out.iter().enumerate().map(|(i, l)| (l.0, i)).collect();
            }
            None => {
                last.insert(l.0, out.len());
                out.push(l);
            }
        }
    }
    out
}

/// A faction or alias a line needs somebody to be in.
#[derive(Debug, Clone, PartialEq)]
enum Role {
    Faction(FormKey),
    Alias(i32),
    List(FormKey),
    /// Nothing says who.
    Script,
    /// As the line that leads to it.
    Before,
}

impl Role {
    fn say(&self, words: &Words) -> String {
        match self {
            Role::Faction(k) => format!("in the faction {}", words.record(k).unwrap_or_else(|| format!("{:06X}", k.id))),
            Role::List(k) => format!("in the list {}", words.record(k).unwrap_or_else(|| format!("{:06X}", k.id))),
            Role::Script => "whoever a script has say it".to_string(),
            Role::Before => "whoever says what leads to it".to_string(),
            Role::Alias(id) => format!("the quest's {}", words.alias(*id).unwrap_or_else(|| format!("alias {id}"))),
        }
    }
}

struct Judged {
    fit: Fit,
    roles: Vec<Role>,
}

/// What one condition says of the character.
enum Verdict {
    /// Names them.
    Named,
    /// Holds for them as one of a kind.
    Kind,
    /// Holds, which says nothing about whose line it is.
    Holds,
    Fails,
    /// Holds once they are this.
    Role(Role),
    /// Changes in play.
    Open,
}

struct Who<'a> {
    key: &'a FormKey,
    traits: &'a Person,
    class: Option<&'a FormKey>,
    factions: &'a [FormKey],
    catalog: &'a DialogueCatalog,
}

impl Who<'_> {
    /// `None` if they can't say it.
    /// `actor` is the alias that says it, in a scene.
    fn judge(&self, line: &RawLine, quest: Option<&RawQuest>, actor: Option<i32>) -> Option<Judged> {
        let mut fit = Fit::Anyone;
        if let Some(speaker) = &line.speaker {
            if speaker != self.key {
                return None;
            }
            fit = Fit::Named;
        }
        let mut roles: Vec<Role> = Vec::new();
        if let Some(id) = actor {
            match self.only(quest, id) {
                Some(base) if base == self.key => fit = Fit::Named,
                Some(_) => return None,
                None => roles.push(Role::Alias(id)),
            }
        }
        for list in [quest.map_or(&[][..], |q| &q.conditions), &line.conditions] {
            let mut from = 0;
            while from < list.len() {
                // Conditions joined by "or" stand together, up to the first that isn't.
                let to = list[from..].iter().position(|c| !c.or).map_or(list.len(), |i| from + i + 1);
                let (mut holds, mut open, mut asked) = (false, false, Vec::new());
                for c in &list[from..to] {
                    match self.verdict(c, quest) {
                        Verdict::Named => (holds, fit) = (true, Fit::Named),
                        Verdict::Kind => (holds, fit) = (true, fit.min(Fit::Kind)),
                        Verdict::Holds => holds = true,
                        Verdict::Fails => {}
                        Verdict::Role(role) => asked.push(role),
                        Verdict::Open => open = true,
                    }
                }
                if !holds && !open {
                    if asked.is_empty() {
                        return None;
                    }
                    roles.extend(asked);
                }
                from = to;
            }
        }
        roles.dedup();
        // Following is a thing any follower does, and has a mark of its own.
        if fit != Fit::Named && roles.iter().any(|r| !matches!(r, Role::Faction(f) if is_following(f))) {
            fit = Fit::Role;
        }
        Some(Judged { fit, roles })
    }

    /// The one character an alias can be, if there is only one.
    fn only<'a>(&'a self, quest: Option<&'a RawQuest>, id: i32) -> Option<&'a FormKey> {
        let alias = quest?.aliases.get(&id)?;
        alias.base.as_ref().or_else(|| self.catalog.placed.get(alias.placed.as_ref()?))
    }

    fn verdict(&self, c: &Condition, quest: Option<&RawQuest>) -> Verdict {
        if c.on != On::Subject {
            return Verdict::Open;
        }
        let Some(wants) = c.wants() else { return Verdict::Open };
        // What the function says of them: naming them, or as one of a kind; and what they'd have to become if it isn't so.
        let (is, yes, role) = match c.function {
            cond::IS_ID => (c.form().is_some_and(|f| f == self.key), Verdict::Named, None),
            cond::IS_REFERENCE => match c.form().and_then(|f| self.catalog.placed.get(f)) {
                Some(base) => (base == self.key, Verdict::Named, None),
                None => return Verdict::Open,
            },
            cond::IS_ALIAS => {
                let id = c.alias().unwrap_or(-1);
                match self.only(quest, id) {
                    Some(base) => (base == self.key, Verdict::Named, None),
                    None => (false, Verdict::Named, Some(Role::Alias(id))),
                }
            }
            cond::IS_VOICE => {
                let Some((asked, own)) = c.form().zip(self.traits.voice.as_ref()) else { return Verdict::Fails };
                (asked == own || self.catalog.lists(asked, own, 0), Verdict::Kind, None)
            }
            cond::IN_FACTION => {
                let Some(asked) = c.form() else { return Verdict::Open };
                (self.factions.contains(asked), Verdict::Kind, Some(Role::Faction(asked.clone())))
            }
            cond::IN_LIST => {
                let Some(asked) = c.form() else { return Verdict::Open };
                (self.catalog.lists(asked, self.key, 0), Verdict::Named, Some(Role::List(asked.clone())))
            }
            cond::IS_RACE => (c.form() == self.traits.race.as_ref(), Verdict::Kind, None),
            cond::IS_CLASS => (c.form() == self.class, Verdict::Kind, None),
            cond::IS_SEX => ((c.number() == 1) == self.traits.female, Verdict::Holds, None),
            cond::IS_CHILD => (self.traits.race.as_ref().is_some_and(|r| self.catalog.children.contains(r)), Verdict::Holds, None),
            _ => return Verdict::Open,
        };
        match (is, wants, role) {
            (true, true, _) => yes,
            (false, false, _) => Verdict::Holds,
            // They can be taken out of a faction, but it is theirs to start with.
            (true, false, Some(_)) => Verdict::Fails,
            (false, true, Some(role)) => Verdict::Role(role),
            _ => Verdict::Fails,
        }
    }
}

fn is_following(faction: &FormKey) -> bool {
    faction.plugin == "skyrim.esm" && faction.id == FOLLOWING
}

fn marks(line: &RawLine) -> Vec<Mark> {
    let mut out: Vec<Mark> = Vec::new();
    for c in &line.conditions {
        let mark = match c.function {
            cond::RELATIONSHIP => Mark::Relationship,
            cond::TEAMMATE | cond::IN_FACTION if c.on == On::Subject && (c.function == cond::TEAMMATE || c.form().is_some_and(is_following)) => match c.wants() {
                Some(true) => Mark::Following,
                Some(false) => Mark::NotFollowing,
                None => continue,
            },
            56 | 58 | 59 | 79 | 543 | 629 => Mark::Quest,
            cond::RANDOM => Mark::Chance,
            cond::PLAYER_SEX => Mark::PlayerSex,
            18 | 62 | 67 | 75 | 149 | 300 | 310 | 359 | 562 => Mark::Where,
            _ => continue,
        };
        if !out.contains(&mark) {
            out.push(mark);
        }
    }
    out.sort();
    out
}

/// The names conditions need, with the aliases of the quest they are in.
struct Words<'a> {
    catalog: &'a DialogueCatalog,
    quest: Option<&'a RawQuest>,
}

impl Names for Words<'_> {
    fn record(&self, key: &FormKey) -> Option<String> {
        let c = self.catalog;
        let person = |k: &FormKey| c.people.get(k).map(|p| p.name.clone());
        let quest = |k: &FormKey| c.quests.get(k).map(|q| q.name.as_ref().map_or_else(|| q.editor_id.clone(), |n| format!("{n} ({})", q.editor_id)));
        person(key).or_else(|| c.placed.get(key).and_then(person)).or_else(|| quest(key)).or_else(|| c.names.get(key).cloned())
    }

    fn alias(&self, id: i32) -> Option<String> {
        self.quest.and_then(|q| q.aliases.get(&id)).map(|a| a.name.clone()).filter(|n| !n.is_empty())
    }
}

fn read_topic(plugin: &PluginFile, texts: &Texts, r: &Record) -> RawTopic {
    let mut t = RawTopic { plugin: plugin.name.clone(), priority: 50.0, kind: *b"CUST", ..RawTopic::default() };
    for s in r.subrecords() {
        match &s.kind {
            b"EDID" => t.editor_id = s.string(),
            b"FULL" => t.prompt = texts.get(&s, false),
            b"PNAM" => t.priority = s.u32().map_or(50.0, f32::from_bits),
            b"QNAM" => t.quest = form_of(plugin, &s),
            b"DATA" if s.data.len() >= 2 => t.category = s.data[1],
            b"SNAM" if s.data.len() >= 4 => t.kind = s.data[..4].try_into().unwrap(),
            _ => {}
        }
    }
    t
}

fn read_line(plugin: &PluginFile, texts: &Texts, r: &Record, topic: FormKey) -> RawLine {
    let mut l = RawLine {
        plugin: plugin.name.clone(),
        topic,
        says: Vec::new(),
        numbers: Vec::new(),
        prompt: None,
        links: Vec::new(),
        walk_away: None,
        shared: None,
        speaker: None,
        before: None,
        flags: 0,
        script: false,
        conditions: Condition::of(plugin, r),
    };
    for s in r.subrecords() {
        match &s.kind {
            b"NAM1" => {
                if let Some(text) = texts.get(&s, true) {
                    if let Some((_, says)) = l.numbers.last_mut() {
                        *says = Some(l.says.len());
                    }
                    l.says.push(text);
                }
            }
            b"TRDT" if s.data.len() >= 13 => l.numbers.push((s.data[12], None)),
            b"RNAM" => l.prompt = texts.get(&s, false),
            b"TCLT" => l.links.extend(form_of(plugin, &s)),
            b"TWAT" => l.walk_away = form_of(plugin, &s),
            b"DNAM" => l.shared = form_of(plugin, &s),
            b"ANAM" => l.speaker = form_of(plugin, &s),
            b"PNAM" => l.before = form_of(plugin, &s),
            b"ENAM" if s.data.len() >= 2 => l.flags = u16::from_le_bytes([s.data[0], s.data[1]]),
            b"DATA" if s.data.len() >= 4 => l.flags = u16::from_le_bytes([s.data[2], s.data[3]]),
            b"VMAD" => l.script = true,
            _ => {}
        }
    }
    l
}

fn read_quest(plugin: &PluginFile, texts: &Texts, r: &Record) -> RawQuest {
    let mut q = RawQuest::default();
    // Those for its dialogue come first; after `NEXT` are those for starting it, then the stages' and the aliases'.
    let first = r.subrecords().take_while(|s| !matches!(&s.kind, b"NEXT" | b"INDX" | b"QOBJ" | b"ANAM" | b"ALST" | b"ALLS"));
    q.conditions = Condition::read_all(plugin, first);
    let mut alias = None;
    for s in r.subrecords() {
        match &s.kind {
            b"EDID" => q.editor_id = s.string(),
            b"FULL" => q.name = texts.get(&s, false),
            b"DNAM" if s.data.len() >= 3 => (q.flags, q.priority) = (u16::from_le_bytes([s.data[0], s.data[1]]), s.data[2]),
            b"ALST" | b"ALLS" => {
                alias = s.u32().map(|n| n as i32);
                if let Some(id) = alias {
                    q.aliases.insert(id, Alias::default());
                }
            }
            b"ALID" | b"ALUA" | b"ALFR" => {
                if let Some(a) = alias.and_then(|id| q.aliases.get_mut(&id)) {
                    match &s.kind {
                        b"ALID" => a.name = s.string(),
                        b"ALUA" => a.base = form_of(plugin, &s),
                        _ => a.placed = form_of(plugin, &s),
                    }
                }
            }
            _ => {}
        }
    }
    q
}

fn read_person(plugin: &PluginFile, texts: &Texts, r: &Record) -> Person {
    let mut p = Person::default();
    let mut editor_id = String::new();
    for s in r.subrecords() {
        match &s.kind {
            b"EDID" => editor_id = s.string(),
            b"FULL" => p.name = texts.get(&s, false).unwrap_or_default(),
            b"ACBS" if s.data.len() >= 20 => (p.female, p.template_flags) = (s.data[0] & 1 != 0, u16::from_le_bytes([s.data[18], s.data[19]])),
            b"TPLT" => p.template = form_of(plugin, &s),
            b"VTCK" => p.voice = form_of(plugin, &s),
            b"RNAM" => p.race = form_of(plugin, &s),
            b"CNAM" => p.class = form_of(plugin, &s),
            // A rank below nought is a faction they aren't in yet.
            b"SNAM" if s.data.len() >= 5 && (s.data[4] as i8) >= 0 => p.factions.extend(form_of(plugin, &s)),
            _ => {}
        }
    }
    if p.name.is_empty() {
        p.name = editor_id;
    }
    p
}

/// What the Creation Kit calls a kind of topic (`SNAM`); the code itself for one that isn't here.
fn kind_name(code: &[u8; 4]) -> String {
    let name = match code {
        b"CUST" => "Custom",
        b"BREA" => "Breath, sprinting",
        b"ENBZ" => "Breath, aiming a bow",
        b"EXBZ" => "Breath, done aiming a bow",
        b"GRNT" => "Grunt in a fight",
        b"LWBS" => "Breath, out of water",
        b"OUTB" => "Out of breath",
        b"PICT" => "Pickpocketed",
        b"VPEL" => "Shout, end of a long one",
        b"VPES" => "Shout, end of a short one",
        b"VPSL" => "Shout, start of a long one",
        b"VPSS" => "Shout, start of a short one",
        b"HELO" => "Hello",
        b"GBYE" => "Goodbye",
        b"SCEN" => "Scene",
        b"IDLE" => "Idle",
        b"PFGT" => "Speaks first",
        b"RUMO" => "Rumours",
        b"HIT_" => "Hit",
        b"TAUT" => "Taunt",
        b"ATCK" => "Attack",
        b"POAT" => "Power attack",
        b"BASH" => "Bash",
        b"BLOC" => "Block",
        b"BLED" => "Bleeding out",
        b"DETH" => "Death",
        b"FLEE" => "Flee",
        b"AVTH" => "Avoid threat",
        b"ALKL" => "Ally killed",
        b"YIEL" => "Yield",
        b"ACYI" => "Accept yield",
        b"NOTC" => "Normal to combat",
        b"COTN" => "Combat to normal",
        b"COLO" => "Combat to lost",
        b"LOTC" => "Lost to combat",
        b"LOTN" => "Lost to normal",
        b"LOIL" => "Lost, idle",
        b"NOTA" => "Normal to alert",
        b"ALTC" => "Alert to combat",
        b"ALTN" => "Alert to normal",
        b"ALIL" => "Alert, idle",
        b"STEA" => "Steal",
        b"STFN" => "Steal, seen by others",
        b"ASSA" => "Assault",
        b"ASNC" => "Assault, seen by others",
        b"MURD" => "Murder",
        b"MUNC" => "Murder, seen by others",
        b"PICC" => "Pickpocket, combat",
        b"PICN" => "Pickpocket",
        b"TRES" => "Trespass",
        b"TRAN" => "Trespass, seen by others",
        b"WTCR" => "Turning into a beast",
        b"AGRE" => "Agrees to an order",
        b"REFU" => "Refuses an order",
        b"MREF" => "Refuses a crime",
        b"FEXT" => "Orders are over",
        b"SHOW" => "Order: show",
        b"FAVO" => "Favour",
        b"FOLL" => "Order: follow",
        b"TITG" => "Time to go",
        b"NOTI" => "Notices a body",
        b"OBCO" => "Watches a fight",
        b"DFDA" => "Finds a friend dead",
        b"PCPS" => "You cast a spell",
        b"PCSS" => "You cast on yourself",
        b"PCSH" => "You shout",
        b"PIRN" => "You aim at them",
        b"KNOO" => "You knock something over",
        b"DEOB" => "You destroy something",
        b"LOOB" => "You try a lock",
        b"STOF" => "You stand on furniture",
        b"SWMW" => "You swing a weapon",
        b"FIWE" => "You shoot a bow",
        b"ZKEY" => "You carry something about",
        b"ACAC" => "You bump into them",
        b"SERU" => "Won't serve you",
        b"BAEX" => "After trading",
        b"TRAI" => "Training",
        b"TREX" => "After training",
        _ => return String::from_utf8_lossy(code).trim_end_matches('_').to_string(),
    };
    name.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsa::tests::temp_dir;
    use crate::conditions::tests::ctda;
    use crate::records::tests::{group, plugin, record, sub, write, zstr};

    fn id(n: u32) -> Vec<u8> {
        n.to_le_bytes().to_vec()
    }

    fn within(topic: u32, lines: &[Vec<u8>]) -> Vec<u8> {
        let mut g = group(&topic.to_le_bytes(), lines);
        g[12] = 7;
        g
    }

    fn topic(form: u32, prompt: &str, kind: &[u8; 4]) -> Vec<u8> {
        let mut subs = vec![sub(b"EDID", &zstr(&format!("Topic{form:X}")))];
        if !prompt.is_empty() {
            subs.push(sub(b"FULL", &zstr(prompt)));
        }
        subs.extend([sub(b"QNAM", &id(0x40)), sub(b"DATA", &[0, if kind == b"CUST" { 0 } else { 7 }, 0, 0]), sub(b"SNAM", kind)]);
        record(b"DIAL", form, &subs, false)
    }

    fn line(form: u32, says: &str, links: &[u32], conditions: &[Vec<u8>]) -> Vec<u8> {
        let mut subs = vec![sub(b"ENAM", &[0; 4])];
        subs.extend(links.iter().map(|l| sub(b"TCLT", &id(*l))));
        let mut data = vec![0u8; 24];
        data[12] = 1;
        subs.push(sub(b"TRDT", &data));
        subs.push(sub(b"NAM1", &zstr(says)));
        subs.extend_from_slice(conditions);
        record(b"INFO", form, &subs, false)
    }

    fn her(function: u16, param: u32) -> Vec<u8> {
        ctda(0, false, function, param, 1.0, 0)
    }

    /// Her (0x20, voice 0x30, faction 0x32) and him (0x21, voice 0x31), and a quest with an alias that is her and one that is anybody.
    fn base(dialogue: &[Vec<u8>], branches: &[Vec<u8>]) -> Vec<u8> {
        let person = |form: u32, name: &str, voice: u32, more: &[Vec<u8>]| {
            let mut acbs = vec![0u8; 24];
            acbs[0] = u8::from(form == 0x20);
            record(b"NPC_", form, &[vec![sub(b"EDID", &zstr(name)), sub(b"ACBS", &acbs), sub(b"VTCK", &id(voice)), sub(b"RNAM", &id(0x33))], more.to_vec()].concat(), false)
        };
        let named = |kind: &[u8; 4], form: u32, name: &str| record(kind, form, &[sub(b"EDID", &zstr(name))], false);
        let quest = [
            sub(b"EDID", &zstr("Chat")), sub(b"DNAM", &[1, 0, 60, 0]), sub(b"NEXT", &[]), ctda(0, false, cond::IS_ID, 0x99, 1.0, 0),
            sub(b"ALST", &id(0)), sub(b"ALID", &zstr("Her")), sub(b"ALUA", &id(0x20)), sub(b"ALST", &id(1)), sub(b"ALID", &zstr("Courier")),
        ];
        plugin(0, &[], &[
            group(b"NPC_", &[person(0x20, "Her", 0x30, &[sub(b"SNAM", &[id(0x32), vec![0; 4]].concat())]), person(0x21, "Him", 0x31, &[])]),
            group(b"VTYP", &[named(b"VTYP", 0x30, "Sultry"), named(b"VTYP", 0x31, "Gruff")]),
            group(b"FACT", &[named(b"FACT", 0x32, "Druids"), named(b"FACT", 0x34, "Thieves")]),
            group(b"FLST", &[record(b"FLST", 0x35, &[sub(b"EDID", &zstr("Voices")), sub(b"LNAM", &id(0x31)), sub(b"LNAM", &id(0x30))], false)]),
            group(b"QUST", &[record(b"QUST", 0x40, &quest, false)]),
            group(b"DLBR", branches),
            group(b"DIAL", dialogue),
        ])
    }

    fn open(dir: &std::path::Path, names: &[&str]) -> DialogueCatalog {
        let plugins: Vec<_> = names.iter().map(|n| PluginFile::open(dir.join(n)).unwrap()).collect();
        DialogueCatalog::new(&plugins, None)
    }

    fn key(id: u32) -> FormKey {
        FormKey { plugin: "a.esp".into(), id }
    }

    #[test]
    fn a_line_is_theirs_by_name_by_kind_for_anyone_or_with_a_role() {
        let dir = temp_dir("dialogue_fit");
        let lines = [
            line(0x201, "named", &[], &[her(cond::IS_ID, 0x20)]),
            line(0x202, "him", &[], &[her(cond::IS_ID, 0x21)]),
            line(0x203, "either", &[], &[ctda(0, true, cond::IS_ID, 0x21, 1.0, 0), her(cond::IS_ID, 0x20)]),
            line(0x204, "voice", &[], &[her(cond::IS_VOICE, 0x30)]),
            line(0x205, "voices", &[], &[her(cond::IS_VOICE, 0x35)]),
            line(0x206, "gruff", &[], &[her(cond::IS_VOICE, 0x31)]),
            line(0x207, "druid", &[], &[her(cond::IN_FACTION, 0x32)]),
            line(0x208, "thief", &[], &[her(cond::IS_VOICE, 0x30), her(cond::IN_FACTION, 0x34)]),
            line(0x209, "anyone", &[], &[ctda(0, false, cond::RANDOM, 0, 40.0, 0)]),
            line(0x20A, "alias", &[], &[her(cond::IS_ALIAS, 0)]),
            line(0x20B, "courier", &[], &[her(cond::IS_ALIAS, 1)]),
            line(0x20C, "not her", &[], &[ctda(0, false, cond::IS_ID, 0x20, 0.0, 0)]),
            line(0x20D, "not him", &[], &[ctda(0, false, cond::IS_ID, 0x21, 0.0, 0)]),
        ];
        write(&dir, "A.esp", &base(&[topic(0x200, "", b"HELO"), within(0x200, &lines)], &[]));
        let c = open(&dir, &["A.esp"]);
        assert!(c.problems().is_empty(), "{:?}", c.problems());
        let d = c.of(&key(0x20)).unwrap();
        let fits: Vec<(&str, Fit)> = d.lines.iter().map(|l| (l.says[0].as_str(), l.fit)).collect();
        assert_eq!(fits, [
            ("named", Fit::Named), ("either", Fit::Named), ("voice", Fit::Kind), ("voices", Fit::Kind), ("druid", Fit::Kind), ("thief", Fit::Role),
            ("anyone", Fit::Anyone), ("alias", Fit::Named), ("courier", Fit::Role), ("not him", Fit::Anyone),
        ]);
        assert_eq!(d.lines[5].roles, ["in the faction Thieves"]);
        assert_eq!(d.lines[8].roles, ["the quest's Courier"]);
        assert_eq!((d.name.as_str(), d.voice.as_deref()), ("Her", Some("Sultry")));
        assert_eq!((d.topics[0].start, d.topics[0].kind.as_str()), (Start::Unprompted, "Hello"));
        let quest = d.topics[0].quest.as_ref().unwrap();
        assert_eq!((quest.editor_id.as_str(), quest.priority, quest.from_the_start, quest.conditions.len()), ("Chat", 60, true, 0), "what starts the quest isn't asked of its lines");
        assert!(c.of(&key(0x99)).is_err());
    }

    #[test]
    fn topics_link_on_and_back_and_say_how_they_come_up() {
        let dir = temp_dir("dialogue_tree");
        let me = || her(cond::IS_ID, 0x20);
        let branch = |form: u32, start: u32, flags: u32, kind: u32| record(b"DLBR", form, &[sub(b"QNAM", &id(0x40)), sub(b"TNAM", &id(kind)), sub(b"DNAM", &id(flags)), sub(b"SNAM", &id(start))], false);
        let following = {
            let mut c = ctda(0, false, cond::TEAMMATE, 0, 1.0, 0);
            c.extend(ctda(3, false, cond::RELATIONSHIP, 0x14, 4.0, 0));
            c
        };
        let dialogue = [
            topic(0x100, "Spend some time?", b"CUST"), within(0x100, &[line(0x201, "I have room.", &[0x101, 0x102, 0x103], &[me(), following])]),
            topic(0x101, "Yes.", b"CUST"), within(0x101, &[line(0x202, "Well...", &[0x100], &[me()])]),
            topic(0x102, "No.", b"CUST"), within(0x102, &[line(0x203, "Another time.", &[], &[me()])]),
            topic(0x103, "His.", b"CUST"), within(0x103, &[line(0x204, "Hm.", &[], &[her(cond::IS_ID, 0x21)])]),
            topic(0x104, "Wait here.", b"CUST"), within(0x104, &[line(0x205, "Fine.", &[], &[me()])]),
            topic(0x105, "", b"IDAT"), within(0x105, &[line(0x206, "Recording.", &[], &[])]),
        ];
        write(&dir, "A.esp", &base(&dialogue, &[branch(0x50, 0x100, 1, 0), branch(0x51, 0x104, 1, 1)]));
        // A later plugin has the last word on a line, deletes one, and puts one in after another's.
        let mut gone = line(0x203, "", &[], &[]);
        gone[8..12].copy_from_slice(&DELETED.to_le_bytes());
        let own = record(b"INFO", 0x0100_0800, &[sub(b"PNAM", &id(0x202)), sub(b"NAM1", &zstr("Later.")), me()], false);
        let patch = plugin(0, &["A.esp"], &[group(b"DIAL", &[within(0x101, &[line(0x202, "Changed.", &[0x100], &[me()]), own]), within(0x102, &[gone])])]);
        write(&dir, "B.esp", &patch);
        let d = open(&dir, &["A.esp", "B.esp"]).of(&key(0x20)).unwrap();
        let find = |p: &str| d.topics.iter().position(|t| t.prompt.as_deref() == Some(p));
        let (ask, yes) = (find("Spend some time?").unwrap(), find("Yes.").unwrap());
        assert_eq!((d.topics[ask].start, d.topics[yes].start, d.topics[find("Wait here.").unwrap()].start), (Start::Opening, Start::Inside, Start::Order));
        assert_eq!((find("No."), find("His."), d.topics.len()), (None, None, 3), "a deleted line and another's leave their topics empty, and a recording isn't said");
        let first = &d.lines[d.topics[ask].lines[0]];
        assert_eq!((&first.links[..], first.dead_links), (&[yes][..], 2));
        assert_eq!(first.marks, [Mark::Relationship, Mark::Following]);
        let answers: Vec<_> = d.topics[yes].lines.iter().map(|l| (d.lines[*l].says[0].as_str(), d.lines[*l].plugin.as_str())).collect();
        assert_eq!(answers, [("Changed.", "B.esp"), ("Later.", "B.esp")]);
        assert_eq!(d.lines[d.topics[yes].lines[0]].links, [ask], "and back again");
        assert_eq!(first.conditions[2].text, "The relationship of Her with something placed in the world (not looked up: 000014 of a.esp) is at least 4 (lover)");
    }

    #[test]
    fn a_scene_says_whose_line_it_is_and_a_line_further_in_is_whose_led_there() {
        let dir = temp_dir("dialogue_scene");
        let me = || her(cond::IS_ID, 0x20);
        let act = |alias: u32, topic: u32| [sub(b"ANAM", &[0, 0]), sub(b"ALID", &id(alias)), sub(b"DATA", &id(topic)), sub(b"ANAM", &[])].concat();
        let scene = record(b"SCEN", 0x60, &[sub(b"EDID", &zstr("Meeting")), act(0, 0x100), act(1, 0x101)], false);
        let dialogue = [
            topic(0x100, "", b"SCEN"), within(0x100, &[line(0x200, "Mine.", &[], &[])]),
            topic(0x101, "", b"SCEN"), within(0x101, &[line(0x201, "The courier's.", &[], &[])]),
            topic(0x102, "", b"HELO"), within(0x102, &[line(0x202, "Hello.", &[0x103], &[me()])]),
            topic(0x103, "And?", b"CUST"), within(0x103, &[line(0x203, "So.", &[0x104], &[])]),
            topic(0x104, "And then?", b"CUST"), within(0x104, &[line(0x204, "That is all.", &[0x103], &[])]),
            topic(0x105, "", b"CUST"), within(0x105, &[line(0x205, "From nowhere.", &[], &[])]),
        ];
        let mut bytes = base(&dialogue, &[]);
        bytes.extend(group(b"SCEN", &[scene]));
        write(&dir, "A.esp", &bytes);
        let d = open(&dir, &["A.esp"]).of(&key(0x20)).unwrap();
        let mut fits: Vec<(&str, Fit, &[String])> = d.lines.iter().map(|l| (l.says[0].as_str(), l.fit, &l.roles[..])).collect();
        fits.sort_by_key(|f| f.0);
        assert_eq!(fits, [
            ("From nowhere.", Fit::Role, &["whoever a script has say it".to_string()][..]), ("Hello.", Fit::Named, &[]), ("Mine.", Fit::Named, &[]), ("So.", Fit::Named, &[]),
            ("That is all.", Fit::Named, &[]), ("The courier's.", Fit::Role, &["the quest's Courier".to_string()][..]),
        ]);
    }

    #[test]
    fn a_borrowed_line_has_the_words_and_the_recording_of_the_one_it_borrows_from() {
        let dir = temp_dir("dialogue_borrowed");
        let borrows = record(b"INFO", 0x207, &[sub(b"DNAM", &id(0x206)), her(cond::IS_ID, 0x20)], false);
        let dialogue = [
            topic(0x105, "", b"IDAT"), within(0x105, &[line(0x206, "Recording.", &[], &[])]),
            topic(0x100, "", b"HELO"), within(0x100, &[borrows, line(0x208, "Own.", &[], &[her(cond::IS_ID, 0x20)])]),
        ];
        write(&dir, "A.esp", &base(&dialogue, &[]));
        let d = open(&dir, &["A.esp"]).of(&key(0x20)).unwrap();
        let got: Vec<_> = d.lines.iter().map(|l| (l.says[0].as_str(), l.spoken.clone())).collect();
        assert_eq!(got, [("Recording.", vec![Spoken::new(&key(0x206), 1, "Chat", "Topic105")]), ("Own.", vec![Spoken::new(&key(0x208), 1, "Chat", "Topic100")])]);
    }

    #[test]
    fn a_voices_recordings_are_listed_by_their_words_whoever_says_them() {
        let dir = temp_dir("dialogue_recorded");
        let response = |number: u8, says: &str| {
            let mut data = vec![0u8; 24];
            data[12] = number;
            [sub(b"TRDT", &data), sub(b"NAM1", &zstr(says))].concat()
        };
        // The first response has no words; the second's must not be taken for it.
        let two = record(b"INFO", 0x207, &[response(1, ""), response(2, "after a pause.")], false);
        let dialogue = [
            topic(0x100, "Time?", b"CUST"), within(0x100, &[line(0x206, "...Zebra.", &[], &[]), two]),
            topic(0x105, "", b"IDAT"), within(0x105, &[line(0x208, "(Laughing)", &[], &[])]),
        ];
        write(&dir, "A.esp", &base(&dialogue, &[]));
        let at = dir.join("sound/voice/a.esp/sultry");
        std::fs::create_dir_all(&at).unwrap();
        for f in ["chat_topic100_00000206_1.fuz", "chat_topic100_00000207_1.fuz", "chat_topic100_00000207_2.fuz", "x_y_00000208_1.fuz", "gone_00_00000299_1.fuz"] {
            std::fs::write(at.join(f), b"").unwrap();
        }
        let all = open(&dir, &["A.esp"]).recorded(&Voices::of(&AssetResolver::new(&dir, []), "Sultry"));
        let got: Vec<_> = all.iter().map(|r| (r.says.as_deref(), r.line.id, r.number, r.prompt.as_deref(), r.topic.as_str(), r.file.named_right)).collect();
        assert_eq!(got, [
            (Some("after a pause."), 0x207, 2, Some("Time?"), "Topic100", true),
            (Some("...Zebra."), 0x206, 1, Some("Time?"), "Topic100", true),
            (Some("(Laughing)"), 0x208, 1, None, "Topic105", false),
            (None, 0x207, 1, Some("Time?"), "Topic100", true),
            (None, 0x299, 1, None, "", false),
        ]);
        assert_eq!((all[0].quest.as_str(), all[4].quest.as_str()), ("Chat", ""));
    }

    #[test]
    fn a_table_of_sized_strings_is_read_and_a_damaged_one_is_not() {
        let mut b = [id(2), id(0), id(7), id(0), id(9), id(8)].concat();
        b.extend([id(4), b"Yes\0".to_vec(), id(3), b"No\0".to_vec()].concat());
        let t = parse_sized_strings(&b).unwrap();
        assert_eq!((t[&7].as_str(), t[&9].as_str()), ("Yes", "No"));
        for cut in 0..b.len() {
            let _ = parse_sized_strings(&b[..cut]);
        }
        assert!(parse_sized_strings(&b[..b.len() - 1]).is_none());
    }

    /// Set `SKYPLUG_TEST_GAME_DIR` and `SKYPLUG_TEST_PREFIX` (and `SKYPLUG_TEST_NPC=plugin:id`) to try it on a real load order; reads only.
    #[test]
    fn real_install_dialogue() {
        let (Some(game), Some(prefix)) = (std::env::var_os("SKYPLUG_TEST_GAME_DIR"), std::env::var_os("SKYPLUG_TEST_PREFIX")) else { return };
        let install = crate::GameInstall::new(game, Some(prefix.into())).unwrap();
        let paths = GamePaths::new(&install, crate::DEFAULT_APPID);
        let resolver = paths.asset_resolver().unwrap();
        let t = std::time::Instant::now();
        let c = DialogueCatalog::for_game(&paths, Some(&resolver)).unwrap();
        println!("read in {:?}: {} topics, {} lines, {} problems", t.elapsed(), c.topics.len(), c.lines.len(), c.problems.len());
        println!("{:?}", c.problems.iter().take(5).collect::<Vec<_>>());
        for who in std::env::var("SKYPLUG_TEST_NPC").unwrap_or_else(|_| "skyrim.esm:013BA1".into()).split(',') {
            let (plugin, id) = who.split_once(':').unwrap();
            let t = std::time::Instant::now();
            let d = c.of(&FormKey { plugin: plugin.to_lowercase(), id: u32::from_str_radix(id, 16).unwrap() }).unwrap();
            let count = |f: Fit| d.lines.iter().filter(|l| l.fit == f).count();
            let unknown: usize = d.lines.iter().flat_map(|l| &l.conditions).filter(|s| !s.decoded).count();
            println!("\n{} ({:?}) in {:?}: named {}, kind {}, anyone {}, role {}; {unknown} conditions not decoded", d.name, d.voice, t.elapsed(), count(Fit::Named), count(Fit::Kind), count(Fit::Anyone), count(Fit::Role));
            let t = std::time::Instant::now();
            let voices = crate::voice::Voices::of(&resolver, d.voice.as_deref().unwrap_or(""));
            let took = t.elapsed();
            for fit in [Fit::Named, Fit::Kind, Fit::Anyone, Fit::Role] {
                let all: Vec<_> = d.lines.iter().filter(|l| l.fit == fit).flat_map(|l| &l.spoken).map(|s| (s, voices.find(s))).collect();
                let odd: Vec<_> = all.iter().filter_map(|(s, r)| r.as_ref().filter(|r| !r.named_right).map(|r| (&s.stem, &r.path))).collect();
                println!("    {fit:?}: {} responses, {} recorded, {} named otherwise {:?}", all.len(), all.iter().filter(|a| a.1.is_some()).count(), odd.len(), odd.iter().take(3).collect::<Vec<_>>());
            }
            println!("    recordings found in {took:?}");
            let t = std::time::Instant::now();
            let whole = c.recorded(&voices);
            println!("    {} recordings in the voice, {} without words, {} named otherwise, listed in {:?}", whole.len(), whole.iter().filter(|r| r.says.is_none()).count(), whole.iter().filter(|r| !r.file.named_right).count(), t.elapsed());
            for r in whole.iter().step_by(whole.len() / 6 + 1).chain(whole.iter().filter(|r| r.says.is_none()).take(6)) {
                println!("      {:?} {:06X} of {} {} [{:?}] {}", r.says, r.line.id, r.line.plugin, r.number, r.prompt, r.file.path);
            }
            for s in d.lines.iter().flat_map(|l| &l.conditions).filter(|s| !s.decoded).map(|s| &s.text).collect::<std::collections::BTreeSet<_>>().iter().take(12) {
                println!("    ? {s}");
            }
            for l in d.lines.iter().filter(|l| l.fit == Fit::Named).take(60) {
                let t = &d.topics[l.topic];
                println!("  [{:?} {}] {:?} -> {:?} links {:?}+{} {:?} {:?}", t.start, t.kind, t.prompt, l.says, l.links, l.dead_links, l.marks, l.conditions.iter().map(|c| c.text.as_str()).collect::<Vec<_>>());
            }
        }
    }
}
