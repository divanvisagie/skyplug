//! A character's level, health, magicka, stamina, skills, spells and perks ([`crate::npc::NpcCatalog::stats`]).
//!
//! Most characters are "auto calculated": the record has no numbers of use, and the game makes them from the race, the class and the
//! level. The rule here was fitted to the results the Creation Kit left in `Skyrim.esm`'s own records (`DNAM`): of 920 characters none of
//! whose skills reach 100, 866 come out the same in every skill and the rest one point off. Where a skill does reach 100 the points left
//! over go to the others in a way that isn't known, and those can be further off ([`Numbers::capped`]).

/// The skills in the order records have them.
pub const SKILLS: [&str; 18] = [
    "One-Handed", "Two-Handed", "Archery", "Block", "Smithing", "Heavy Armor", "Light Armor", "Pickpocket", "Lockpicking", "Sneak", "Alchemy", "Speech", "Alteration",
    "Conjuration", "Destruction", "Illusion", "Restoration", "Enchanting",
];
/// The skill a race starts from, before its own bonus.
pub(crate) const SKILL_START: i32 = 15;
const SKILL_MOST: i32 = 100;

/// What sets the level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    Fixed(u16),
    /// The player's times `times`, not under `least` nor, unless that is 0, over `most`.
    Player { times: f32, least: u16, most: u16 },
}

impl Default for Level {
    fn default() -> Self {
        Level::Fixed(1)
    }
}

/// The game settings the sums use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// `iAVDSkillsLevelUp`: skill points a level.
    pub skills: i32,
    /// `iAVDhmsLevelUp`: points of health, magicka and stamina a level.
    pub attributes: i32,
    /// `fNPCHealthLevelBonus`: health a level on top.
    pub health: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { skills: 8, attributes: 10, health: 5.0 }
    }
}

/// Something a character can do: a spell, a power, a shout, a perk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ability {
    /// The in-game name, or the editor ID without one.
    pub name: String,
    pub editor_id: String,
    pub kind: &'static str,
    /// A perk's rank; 0 for the rest.
    pub rank: u8,
    /// From the race, not the character's own record.
    pub racial: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NpcStats {
    pub class: String,
    pub race: String,
    pub level: Level,
    /// The game works the numbers out; otherwise the record's own skills are used.
    pub auto: bool,
    pub essential: bool,
    pub protected: bool,
    pub settings: Settings,
    /// What the race starts with, and the class's weights.
    pub start: [f32; 3],
    pub race_skills: [i32; 18],
    pub skill_weights: [u8; 18],
    pub attribute_weights: [u8; 3],
    /// Health, magicka and stamina added by the record.
    pub offsets: [i16; 3],
    /// The record's own skills with what it adds to them.
    pub own_skills: [i32; 18],
    pub abilities: Vec<Ability>,
    pub perks: Vec<Ability>,
    pub notes: Vec<String>,
}

/// The numbers at a level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Numbers {
    pub level: u16,
    pub health: i32,
    pub magicka: i32,
    pub stamina: i32,
    pub skills: [i32; 18],
    /// A calculated skill reached 100, so the others are likely a little higher than said.
    pub capped: bool,
}

impl NpcStats {
    /// The character's level when the player's is `player`.
    pub fn level_for(&self, player: u16) -> u16 {
        match self.level {
            Level::Fixed(n) => n.max(1),
            Level::Player { times, least, most } => {
                let n = (f32::from(player) * times) as u16;
                n.min(if most == 0 { u16::MAX } else { most }).max(least).max(1)
            }
        }
    }

    /// The numbers at this level of the character's.
    pub fn at(&self, level: u16) -> Numbers {
        let ups = i32::from(level.max(1)) - 1;
        let mut attributes = [0, 1, 2].map(|k| self.start[k] as i32 + i32::from(self.offsets[k]));
        let mut skills = self.own_skills;
        let mut capped = false;
        if self.auto {
            for (a, more) in attributes.iter_mut().zip(share(&self.attribute_weights, self.settings.attributes * ups)) {
                *a += more;
            }
            attributes[0] += (self.settings.health * ups as f32) as i32;
            for ((s, start), more) in skills.iter_mut().zip(self.race_skills).zip(share(&self.skill_weights, self.settings.skills * ups)) {
                capped |= start + more > SKILL_MOST;
                *s = (start + more).min(SKILL_MOST);
            }
        }
        let [health, magicka, stamina] = attributes;
        Numbers { level: level.max(1), health, magicka, stamina, skills, capped }
    }
}

/// `points` shared out by weight, in whole points: what is left after rounding down goes to the largest remainders, the last first.
fn share(weights: &[u8], points: i32) -> Vec<i32> {
    let total: i32 = weights.iter().map(|w| i32::from(*w)).sum();
    if total == 0 || points <= 0 {
        return vec![0; weights.len()];
    }
    let part = |w: u8| points * i32::from(w);
    let mut out: Vec<i32> = weights.iter().map(|w| part(*w) / total).collect();
    let left = (points - out.iter().sum::<i32>()).max(0) as usize;
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(part(weights[i]) % total), std::cmp::Reverse(i)));
    for &i in order.iter().take(left) {
        out[i] += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Skyrim.esm's own results: EncDremoraWarlock04 and MQ305SovngardeBardDrummer.
    #[test]
    fn the_numbers_are_the_ones_the_game_files_have() {
        let mut weights = [0; 18];
        for (i, w) in [(9, 2), (12, 2), (13, 1), (14, 3), (16, 3)] {
            weights[i] = w;
        }
        let warlock = NpcStats { auto: true, level: Level::Fixed(27), start: [50.0; 3], race_skills: [15; 18], skill_weights: weights, attribute_weights: [2, 4, 0], offsets: [0, 100, 0], ..Default::default() };
        let n = warlock.at(27);
        assert_eq!((n.health, n.magicka, n.stamina, n.capped), (267, 323, 50, false));
        assert_eq!([9, 12, 13, 14, 16].map(|i| n.skills[i] - 15), [38, 38, 19, 56, 57]);
        assert_eq!(n.skills[0], 15);
        let drummer = NpcStats { auto: true, start: [50.0; 3], attribute_weights: [4, 0, 2], ..Default::default() };
        let n = drummer.at(30);
        assert_eq!((n.health, n.magicka, n.stamina), (388, 50, 147));
        assert!(warlock.at(46).capped);
    }

    #[test]
    fn a_level_follows_the_player_between_its_limits_and_a_set_character_keeps_their_numbers() {
        let mut s = NpcStats { level: Level::Player { times: 1.5, least: 10, most: 40 }, own_skills: [33; 18], start: [50.0, 60.0, 70.0], offsets: [5, 0, -10], ..Default::default() };
        assert_eq!([1, 20, 60].map(|p| s.level_for(p)), [10, 30, 40]);
        s.level = Level::Player { times: 1.0, least: 0, most: 0 };
        assert_eq!([1, 200].map(|p| s.level_for(p)), [1, 200]);
        let n = s.at(30);
        assert_eq!((n.health, n.magicka, n.stamina, n.skills), (55, 60, 60, [33; 18]));
    }
}
