//! Values that documents, results and diagnostics write as one of a few words.

/// Declare an enum together with the word each value is written as. The word is in
/// one place, and a `match` on the enum has to cover every value.
macro_rules! names {
    (
        $(#[$about:meta])*
        $vis:vis enum $name:ident {
            $($(#[$note:meta])* $value:ident = $word:literal,)+
        }
    ) => {
        $(#[$about])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash,
            serde::Serialize, serde::Deserialize,
        )]
        $vis enum $name {
            $($(#[$note])* #[serde(rename = $word)] $value,)+
        }
        #[allow(dead_code)]
        impl $name {
            /// Every value, in the order declared.
            pub const ALL: &'static [Self] = &[$(Self::$value),+];
            /// The value written as `word`, or `None` for any other word.
            pub fn named(word: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.as_str() == word)
            }
            /// The word this value is written as.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$value => $word,)+
                }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}
pub(crate) use names;
