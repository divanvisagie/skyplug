//! The conditions (`CTDA`) records carry, and what they say in words.
//!
//! A condition calls one of the game's functions on somebody and compares what it gives with a number or a global. What isn't known here
//! (a function without a name, a parameter that is a code of the game's own) is said to be undecoded instead of guessed at.

use crate::armour::FormKey;
use crate::records::{PluginFile, Record};

mod functions;
use functions::{FUNCTIONS, VALUES};

/// What kind of thing a function's parameter is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Param {
    None,
    Number,
    /// Text of its own, in a subrecord after the condition.
    Text,
    /// An alias of the quest the record belongs to.
    Alias,
    /// One of an actor's values.
    Value,
    Sex,
    /// A record.
    Form,
    /// Somebody or something in the world; an alias if the condition says so.
    Ref,
    /// A code whose meaning isn't in our list.
    Coded,
}

/// On whom the function is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum On {
    /// The one speaking.
    Subject,
    /// The one spoken to.
    Target,
    Reference(FormKey),
    CombatTarget,
    LinkedReference,
    Alias(i32),
    /// The game's other ways (package data, event data), by number.
    Other(u32),
}

/// What the function's answer is compared with.
#[derive(Debug, Clone, PartialEq)]
pub enum Against {
    Number(f32),
    Global(FormKey),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub function: u16,
    /// 0 is, 1 is not, 2 above, 3 at least, 4 below, 5 at most.
    pub op: u8,
    pub against: Against,
    /// Joined with the next by "or" instead of "and".
    pub or: bool,
    pub on: On,
    raw: [u32; 2],
    /// The parameters as records, whether they are or not.
    forms: [FormKey; 2],
    texts: [Option<String>; 2],
    use_aliases: bool,
    use_package: bool,
}

/// A condition in words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Said {
    pub text: String,
    /// All of it is known. If not, the text says what isn't.
    pub decoded: bool,
    /// Joined with the next by "or".
    pub or: bool,
}

pub const RELATIONSHIP: u16 = 403;
pub const IS_ID: u16 = 72;
pub const IN_FACTION: u16 = 71;
pub const IS_ALIAS: u16 = 566;
pub const IS_VOICE: u16 = 426;
pub const IS_RACE: u16 = 69;
pub const IS_SEX: u16 = 70;
pub const IS_CLASS: u16 = 68;
pub const IS_CHILD: u16 = 365;
pub const IS_REFERENCE: u16 = 136;
pub const IN_LIST: u16 = 372;
pub const TEAMMATE: u16 = 453;
pub const RANDOM: u16 = 77;
pub const PLAYER_SEX: u16 = 131;

/// Functions that are true or false: number, what is said if so, and if not. `{o}` is on whom, `{p}` and `{q}` the parameters.
#[rustfmt::skip]
const YES_NO: &[(u16, &str, &str)] = &[
    (IS_ID, "{o} is {p}", "{o} isn't {p}"),
    (IS_VOICE, "{o} has the voice {p}", "{o} doesn't have the voice {p}"),
    (IN_FACTION, "{o} is in the faction {p}", "{o} isn't in the faction {p}"),
    (IS_ALIAS, "{o} is the quest's {p}", "{o} isn't the quest's {p}"),
    (IS_RACE, "{o} is of the race {p}", "{o} isn't of the race {p}"),
    (IS_SEX, "{o} is {p}", "{o} isn't {p}"),
    (IS_CLASS, "{o} has the class {p}", "{o} doesn't have the class {p}"),
    (IS_CHILD, "{o} is a child", "{o} isn't a child"),
    (IS_REFERENCE, "{o} is {p}", "{o} isn't {p}"),
    (IN_LIST, "{o} is in the list {p}", "{o} isn't in the list {p}"),
    (TEAMMATE, "{o} follows you", "{o} doesn't follow you"),
    (PLAYER_SEX, "you are {p}", "you aren't {p}"),
    (130, "you are of the race {p}", "you aren't of the race {p}"),
    (132, "you are in the faction {p}", "you aren't in the faction {p}"),
    (46, "{o} is dead", "{o} is alive"),
    (49, "{o} is asleep", "{o} is awake"),
    (50, "{o} has talked to you before", "{o} hasn't talked to you before"),
    (56, "the quest {p} is running", "the quest {p} isn't running"),
    (543, "the quest {p} is completed", "the quest {p} isn't completed"),
    (59, "stage {q} of the quest {p} is done", "stage {q} of the quest {p} isn't done"),
    (67, "{o} is in {p}", "{o} isn't in {p}"),
    (310, "{o} is in the world {p}", "{o} isn't in the world {p}"),
    (359, "{o} is at {p}", "{o} isn't at {p}"),
    (562, "the place has the keyword {p}", "the place doesn't have the keyword {p}"),
    (300, "{o} is indoors", "{o} is outdoors"),
    (289, "{o} is in combat", "{o} isn't in combat"),
    (286, "{o} is sneaking", "{o} isn't sneaking"),
    (249, "{o} is talking with you", "{o} isn't talking with you"),
    (255, "{o} is open for business", "{o} isn't open for business"),
    (125, "{o} is a guard", "{o} isn't a guard"),
    (35, "{o} is disabled", "{o} is enabled"),
    (62, "it is raining", "it isn't raining"),
    (75, "it is snowing", "it isn't snowing"),
    (161, "{o} is busy with {p}", "{o} isn't busy with {p}"),
    (182, "{o} has {p} equipped", "{o} doesn't have {p} equipped"),
    (214, "the effect {p} is on {o}", "the effect {p} isn't on {o}"),
    (248, "the scene {p} is playing", "the scene {p} isn't playing"),
    (264, "{o} has the spell {p}", "{o} doesn't have the spell {p}"),
    (448, "{o} has the perk {p}", "{o} doesn't have the perk {p}"),
    (560, "{o} has the keyword {p}", "{o} doesn't have the keyword {p}"),
    (682, "{o} wears something with the keyword {p}", "{o} wears nothing with the keyword {p}"),
    (635, "you are giving {o} orders", "you aren't giving {o} orders"),
    (654, "a bribe would work", "a bribe wouldn't work"),
    (655, "a threat would work", "a threat wouldn't work"),
    (254, "{o} is of a race you could play", "{o} isn't of a race you could play"),
];

/// Functions that give a number: what it is of.
#[rustfmt::skip]
const NUMBERS: &[(u16, &str)] = &[
    (1, "the distance from {o} to {p}"),
    (14, "the {p} of {o}"),
    (277, "the base {p} of {o}"),
    (640, "how much of the {p} is left to {o}"),
    (18, "the hour"),
    (47, "how many of {p} {o} has"),
    (48, "the gold of {o}"),
    (58, "the stage of the quest {p}"),
    (73, "the rank of {o} in the faction {p}"),
    (74, "the global {p}"),
    (80, "the level of {o}"),
    (84, "how many of {p} are dead"),
    (170, "the day of the week"),
    (459, "the bounty with {p}"),
    (629, "the variable {q} of the quest {p}"),
];

/// What the game calls the ranks of a relationship, from -4 to 4.
const RANKS: [&str; 9] = ["archnemesis", "enemy", "foe", "rival", "acquaintance", "friend", "confidant", "ally", "lover"];

/// The player, as a reference and as a base.
pub fn is_player(key: &FormKey) -> bool {
    key.plugin == "skyrim.esm" && matches!(key.id, 0x14 | 0x7)
}

/// What the text needs to know of records and of the quest's aliases: `None` for one that isn't in the load order.
pub trait Names {
    fn record(&self, key: &FormKey) -> Option<String>;
    fn alias(&self, id: i32) -> Option<String>;
}

/// Only people placed in the world are read, not things and markers.
fn not_looked_up(key: &FormKey) -> String {
    format!("something placed in the world (not looked up: {:06X} of {})", key.id, key.plugin)
}

impl Condition {
    /// A record's conditions, those of `subs` that are.
    pub(crate) fn read_all<'a>(plugin: &PluginFile, subs: impl Iterator<Item = crate::records::Sub<'a>>) -> Vec<Condition> {
        let mut out: Vec<Condition> = Vec::new();
        for s in subs {
            match &s.kind {
                b"CTDA" if s.data.len() >= 28 => {
                    let at = |o: usize| u32::from_le_bytes(s.data[o..o + 4].try_into().unwrap());
                    let key = |f: u32| {
                        let (plugin, id) = plugin.resolve(f);
                        FormKey { plugin, id }
                    };
                    let kind = s.data[0];
                    let mut on = match at(20) {
                        0 => On::Subject,
                        1 => On::Target,
                        2 => On::Reference(key(at(24))),
                        3 => On::CombatTarget,
                        4 => On::LinkedReference,
                        5 => On::Alias(if s.data.len() >= 32 { at(28) as i32 } else { -1 }),
                        n => On::Other(n),
                    };
                    if kind & 0x10 != 0 {
                        on = match on {
                            On::Subject => On::Target,
                            On::Target => On::Subject,
                            other => other,
                        };
                    }
                    out.push(Condition {
                        function: u16::from_le_bytes([s.data[8], s.data[9]]),
                        op: kind >> 5,
                        against: if kind & 4 != 0 { Against::Global(key(at(4))) } else { Against::Number(f32::from_bits(at(4))) },
                        or: kind & 1 != 0,
                        on,
                        raw: [at(12), at(16)],
                        forms: [key(at(12)), key(at(16))],
                        texts: [None, None],
                        use_aliases: kind & 2 != 0,
                        use_package: kind & 8 != 0,
                    });
                }
                b"CIS1" | b"CIS2" => {
                    if let Some(c) = out.last_mut() {
                        c.texts[usize::from(s.kind[3] - b'1')] = Some(s.string());
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub(crate) fn of(plugin: &PluginFile, r: &Record) -> Vec<Condition> {
        Self::read_all(plugin, r.subrecords())
    }

    fn entry(&self) -> Option<&'static (u16, &'static str, Param, Param)> {
        FUNCTIONS.binary_search_by_key(&self.function, |f| f.0).ok().map(|i| &FUNCTIONS[i])
    }

    fn param(&self, k: usize) -> Param {
        let kind = self.entry().map_or(Param::None, |e| if k == 0 { e.2 } else { e.3 });
        match kind {
            Param::Ref if self.use_aliases => Param::Alias,
            Param::Ref if self.use_package => Param::Coded,
            other => other,
        }
    }

    /// The first parameter, if it is a record.
    pub fn form(&self) -> Option<&FormKey> {
        matches!(self.param(0), Param::Form | Param::Ref).then_some(&self.forms[0])
    }

    /// The first parameter, if it is an alias of the quest.
    pub fn alias(&self) -> Option<i32> {
        (self.param(0) == Param::Alias).then_some(self.raw[0] as i32)
    }

    /// The first parameter as the plugin has it.
    pub fn number(&self) -> u32 {
        self.raw[0]
    }

    /// Whether `value` passes; `None` if it is compared with a global, whose value changes in play.
    pub fn passes(&self, value: f32) -> Option<bool> {
        let Against::Number(n) = self.against else { return None };
        Some(match self.op {
            0 => value == n,
            1 => value != n,
            2 => value > n,
            3 => value >= n,
            4 => value < n,
            5 => value <= n,
            _ => return None,
        })
    }

    /// For a function that is true or false: which it has to be, or `None` if both do or neither.
    pub fn wants(&self) -> Option<bool> {
        match (self.passes(1.0)?, self.passes(0.0)?) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    }

    /// In words. `speaker` is what the one speaking is called.
    pub fn say(&self, names: &dyn Names, speaker: &str) -> Said {
        let mut decoded = true;
        let on = match &self.on {
            On::Subject => speaker.to_string(),
            On::Target => "the one spoken to".to_string(),
            On::Reference(key) if is_player(key) => "the player".to_string(),
            On::Reference(key) if key.id == 0 => "nothing".to_string(),
            On::Reference(key) => names.record(key).unwrap_or_else(|| {
                decoded = false;
                not_looked_up(key)
            }),
            On::CombatTarget => format!("the one {speaker} fights"),
            On::LinkedReference => format!("what {speaker} is linked to"),
            On::Alias(id) => names.alias(*id).map_or_else(|| format!("the quest's alias {id}"), |a| format!("the quest's {a}")),
            On::Other(_) => {
                decoded = false;
                "somebody (not decoded)".to_string()
            }
        };
        let mut param = |k: usize| match self.param(k) {
            Param::None => String::new(),
            Param::Number => (self.raw[k] as i32).to_string(),
            Param::Text => self.texts[k].as_deref().map_or("(none)", |t| t.trim_start_matches("::").trim_end_matches("_var")).to_string(),
            Param::Alias => names.alias(self.raw[k] as i32).unwrap_or_else(|| format!("alias {}", self.raw[k] as i32)),
            Param::Value => match VALUES.get(self.raw[k] as usize) {
                Some(v) => v.to_string(),
                None => {
                    decoded = false;
                    format!("value {} (not decoded)", self.raw[k])
                }
            },
            Param::Sex => if self.raw[k] == 0 { "male" } else { "female" }.to_string(),
            Param::Form | Param::Ref => match names.record(&self.forms[k]) {
                _ if is_player(&self.forms[k]) => "you".to_string(),
                Some(name) => name,
                None if self.forms[k].id == 0 => "nothing".to_string(),
                None => {
                    decoded = false;
                    if self.param(k) == Param::Ref { not_looked_up(&self.forms[k]) } else { format!("a record we couldn't find ({:06X} of {})", self.forms[k].id, self.forms[k].plugin) }
                }
            },
            Param::Coded => {
                decoded = false;
                format!("code {} (not decoded)", self.raw[k])
            }
        };
        let (p, q) = (param(0), param(1));
        let value = match &self.against {
            Against::Number(n) => format!("{n}"),
            Against::Global(key) => format!(
                "the global {}",
                names.record(key).unwrap_or_else(|| {
                    decoded = false;
                    format!("{:06X} of {} (not found)", key.id, key.plugin)
                })
            ),
        };
        let compare = ["is", "is not", "is above", "is at least", "is below", "is at most"].get(usize::from(self.op)).copied().unwrap_or_else(|| {
            decoded = false;
            "compares (not decoded) with"
        });
        let fill = |t: &str| t.replace("{o}", &on).replace("{p}", &p).replace("{q}", &q);
        let yes_no = YES_NO.iter().find(|f| f.0 == self.function).zip(self.wants());
        let text = if self.function == IS_ID && on == speaker && p == speaker && self.wants().is_some() {
            format!("{} {speaker}", if self.wants() == Some(true) { "only for" } else { "never for" })
        } else if let Some(((_, yes, no), wants)) = yes_no {
            fill(if wants { yes } else { no })
        } else if self.function == RANDOM && matches!(self.op, 4 | 5) && matches!(self.against, Against::Number(_)) {
            format!("by chance, {value}% of the time")
        } else if self.function == RELATIONSHIP {
            let rank = match self.against {
                Against::Number(n) if n.fract() == 0.0 && (-4.0..=4.0).contains(&n) => format!("{value} ({})", RANKS[(n + 4.0) as usize]),
                _ => value,
            };
            format!("the relationship of {on} with {p} {compare} {rank}")
        } else if let Some((_, what)) = NUMBERS.iter().find(|f| f.0 == self.function) {
            format!("{} {compare} {value}", fill(what))
        } else {
            // The game's own name for it, which is all we know.
            let name = self.entry().map(|e| e.1);
            decoded &= name.is_some();
            let params: Vec<&str> = [p.as_str(), q.as_str()].into_iter().filter(|t| !t.is_empty()).collect();
            let params = if params.is_empty() { String::new() } else { format!(" ({})", params.join(", ")) };
            match name {
                Some(name) => format!("{name}{params} of {on} {compare} {value}"),
                None => format!("function {} (not decoded) of {on} {compare} {value}", self.function),
            }
        };
        let mut text = text;
        if let Some(first) = text.get(..1) {
            text = first.to_uppercase() + &text[1..];
        }
        Said { text, decoded, or: self.or }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bsa::tests::temp_dir;
    use crate::records::tests::{group, plugin, record, sub, write, zstr};

    /// A `CTDA`: the operator, "or", the function, its first parameter, what it is compared with, and on whom.
    pub(crate) fn ctda(op: u8, or: bool, function: u16, param: u32, value: f32, on: u32) -> Vec<u8> {
        let mut b = vec![op << 5 | u8::from(or), 0, 0, 0];
        b.extend(value.to_le_bytes());
        b.extend(u32::from(function).to_le_bytes());
        b.extend(param.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend(on.to_le_bytes());
        b.extend(0x14u32.to_le_bytes());
        b.extend((-1i32).to_le_bytes());
        sub(b"CTDA", &b)
    }

    struct Fixed;
    impl Names for Fixed {
        fn record(&self, key: &FormKey) -> Option<String> {
            (key.id == 0x10).then(|| "Maerin".to_string())
        }
        fn alias(&self, id: i32) -> Option<String> {
            (id == 3).then(|| "Courier".to_string())
        }
    }

    fn read(tag: &str, subs: &[Vec<u8>]) -> Vec<Condition> {
        let p = write(&temp_dir(tag), "C.esp", &plugin(0, &["Skyrim.esm"], &[group(b"INFO", &[record(b"INFO", 0x0100_0001, subs, false)])]));
        let p = PluginFile::open(p).unwrap();
        Condition::of(&p, &p.records(b"INFO").unwrap().records[0])
    }

    #[test]
    fn the_functions_are_in_order_so_they_can_be_searched() {
        assert!(FUNCTIONS.windows(2).all(|w| w[0].0 < w[1].0));
        for n in YES_NO.iter().map(|f| f.0).chain(NUMBERS.iter().map(|f| f.0)) {
            assert!(FUNCTIONS.iter().any(|f| f.0 == n), "{n}");
        }
    }

    #[test]
    fn conditions_are_said_in_words_and_what_is_not_known_is_said_to_be() {
        let mut quest_variable = ctda(0, false, 629, 0x10, 1.0, 0);
        quest_variable.extend(sub(b"CIS2", &zstr("::Paid_var")));
        let list = read("conditions_said", &[
            ctda(0, false, IS_ID, 0x10, 1.0, 0),
            ctda(1, true, IS_ID, 0x10, 1.0, 0),
            ctda(3, false, RELATIONSHIP, 0x14, 3.0, 0),
            ctda(5, false, RANDOM, 0, 40.0, 0),
            ctda(0, false, PLAYER_SEX, 1, 1.0, 0),
            ctda(0, false, IS_ALIAS, 3, 0.0, 0),
            quest_variable,
            ctda(0, false, 289, 0, 0.0, 1),
            ctda(0, false, 5, 0, 1.0, 0),
            ctda(0, false, 9999, 7, 1.0, 0),
            ctda(0, false, IS_ID, 0x99, 1.0, 0),
            ctda(0, false, IN_FACTION, 0x10, 1.0, 2),
        ]);
        let said: Vec<Said> = list.iter().map(|c| c.say(&Fixed, "she")).collect();
        let text: Vec<&str> = said.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, [
            "She is Maerin",
            "She isn't Maerin",
            "The relationship of she with you is at least 3 (ally)",
            "By chance, 40% of the time",
            "You are female",
            "She isn't the quest's Courier",
            "The variable Paid of the quest Maerin is 1",
            "The one spoken to isn't in combat",
            "GetLocked of she is 1",
            "Function 9999 (not decoded) of she is 1",
            "She is a record we couldn't find (000099 of skyrim.esm)",
            "The player is in the faction Maerin",
        ]);
        let unknown: Vec<usize> = said.iter().enumerate().filter(|(_, s)| !s.decoded).map(|(i, _)| i).collect();
        assert_eq!(unknown, [9, 10]);
        assert!(said[1].or && !said[0].or);
    }

    #[test]
    fn what_a_yes_or_no_has_to_be() {
        let list = read("conditions_yes_no", &[ctda(0, false, IS_ID, 1, 1.0, 0), ctda(1, false, IS_ID, 1, 1.0, 0), ctda(2, false, IS_ID, 1, 0.0, 0), ctda(3, false, IS_ID, 1, 0.0, 0)]);
        assert_eq!(list.iter().map(|c| c.wants()).collect::<Vec<_>>(), [Some(true), Some(false), Some(true), None]);
        assert_eq!(list[0].form().map(|f| f.id), Some(1));
        assert_eq!(list[0].alias(), None);
    }
}
