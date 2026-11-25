//! The 64 emoji of the SAS short authentication string, in the order the Matrix specification
//! defines them (section 11.12.2.2.3). The symbols and names are copied from mautrix-go
//! `crypto/verificationhelper/sas.go` (Mozilla Public License 2.0), which carries the same table.

/// One emoji of the SAS display: the glyph and its English name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Emoji {
    /// The glyph, as Matrix clients display it.
    pub symbol: &'static str,
    /// The name that goes with the glyph.
    pub name: &'static str,
}

/// The 64-entry SAS emoji table. An index is six bits of the SAS value.
pub const EMOJI: [Emoji; 64] = [
    Emoji {
        symbol: "🐶",
        name: "Dog",
    },
    Emoji {
        symbol: "🐱",
        name: "Cat",
    },
    Emoji {
        symbol: "🦁",
        name: "Lion",
    },
    Emoji {
        symbol: "🐎",
        name: "Horse",
    },
    Emoji {
        symbol: "🦄",
        name: "Unicorn",
    },
    Emoji {
        symbol: "🐷",
        name: "Pig",
    },
    Emoji {
        symbol: "🐘",
        name: "Elephant",
    },
    Emoji {
        symbol: "🐰",
        name: "Rabbit",
    },
    Emoji {
        symbol: "🐼",
        name: "Panda",
    },
    Emoji {
        symbol: "🐓",
        name: "Rooster",
    },
    Emoji {
        symbol: "🐧",
        name: "Penguin",
    },
    Emoji {
        symbol: "🐢",
        name: "Turtle",
    },
    Emoji {
        symbol: "🐟",
        name: "Fish",
    },
    Emoji {
        symbol: "🐙",
        name: "Octopus",
    },
    Emoji {
        symbol: "🦋",
        name: "Butterfly",
    },
    Emoji {
        symbol: "🌷",
        name: "Flower",
    },
    Emoji {
        symbol: "🌳",
        name: "Tree",
    },
    Emoji {
        symbol: "🌵",
        name: "Cactus",
    },
    Emoji {
        symbol: "🍄",
        name: "Mushroom",
    },
    Emoji {
        symbol: "🌏",
        name: "Globe",
    },
    Emoji {
        symbol: "🌙",
        name: "Moon",
    },
    Emoji {
        symbol: "☁",
        name: "Cloud",
    },
    Emoji {
        symbol: "🔥",
        name: "Fire",
    },
    Emoji {
        symbol: "🍌",
        name: "Banana",
    },
    Emoji {
        symbol: "🍎",
        name: "Apple",
    },
    Emoji {
        symbol: "🍓",
        name: "Strawberry",
    },
    Emoji {
        symbol: "🌽",
        name: "Corn",
    },
    Emoji {
        symbol: "🍕",
        name: "Pizza",
    },
    Emoji {
        symbol: "🎂",
        name: "Cake",
    },
    Emoji {
        symbol: "❤",
        name: "Heart",
    },
    Emoji {
        symbol: "😀",
        name: "Smiley",
    },
    Emoji {
        symbol: "🤖",
        name: "Robot",
    },
    Emoji {
        symbol: "🎩",
        name: "Hat",
    },
    Emoji {
        symbol: "👓",
        name: "Glasses",
    },
    Emoji {
        symbol: "🔧",
        name: "Spanner",
    },
    Emoji {
        symbol: "🎅",
        name: "Santa",
    },
    Emoji {
        symbol: "👍",
        name: "Thumbs Up",
    },
    Emoji {
        symbol: "☂",
        name: "Umbrella",
    },
    Emoji {
        symbol: "⌛",
        name: "Hourglass",
    },
    Emoji {
        symbol: "⏰",
        name: "Clock",
    },
    Emoji {
        symbol: "🎁",
        name: "Gift",
    },
    Emoji {
        symbol: "💡",
        name: "Light Bulb",
    },
    Emoji {
        symbol: "📕",
        name: "Book",
    },
    Emoji {
        symbol: "✏",
        name: "Pencil",
    },
    Emoji {
        symbol: "📎",
        name: "Paperclip",
    },
    Emoji {
        symbol: "✂",
        name: "Scissors",
    },
    Emoji {
        symbol: "🔒",
        name: "Lock",
    },
    Emoji {
        symbol: "🔑",
        name: "Key",
    },
    Emoji {
        symbol: "🔨",
        name: "Hammer",
    },
    Emoji {
        symbol: "☎",
        name: "Telephone",
    },
    Emoji {
        symbol: "🏁",
        name: "Flag",
    },
    Emoji {
        symbol: "🚂",
        name: "Train",
    },
    Emoji {
        symbol: "🚲",
        name: "Bicycle",
    },
    Emoji {
        symbol: "✈",
        name: "Aeroplane",
    },
    Emoji {
        symbol: "🚀",
        name: "Rocket",
    },
    Emoji {
        symbol: "🏆",
        name: "Trophy",
    },
    Emoji {
        symbol: "⚽",
        name: "Ball",
    },
    Emoji {
        symbol: "🎸",
        name: "Guitar",
    },
    Emoji {
        symbol: "🎺",
        name: "Trumpet",
    },
    Emoji {
        symbol: "🔔",
        name: "Bell",
    },
    Emoji {
        symbol: "⚓",
        name: "Anchor",
    },
    Emoji {
        symbol: "🎧",
        name: "Headphones",
    },
    Emoji {
        symbol: "📁",
        name: "Folder",
    },
    Emoji {
        symbol: "📌",
        name: "Pin",
    },
];
