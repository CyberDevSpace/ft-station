// SPDX-License-Identifier: GPL-3.0-only
//! Algorithm from UaHam Bridge `src/adif.rs` (MIT).
//!
//! ADIF that comes from outside the program: a record the site's page sends, LoTW's list, a file
//! TQSL signed.
//!
//! [`crate::adif::parse`] reads the operator's own log and does not fit what is read here. It
//! copies the text as characters, four bytes each, and LoTW's list may be 128 MiB. It gives no
//! field of a header, and a list says in one how many records it holds; nor whether there was a
//! header at all, which is how a page of HTML, LoTW's refusal, is told from a list. It counts a
//! length in characters only, where other programs count the bytes of UTF-8. And it keeps a value
//! with the blanks around it.
//!
//! This reader borrows from the text and reads one tag at a time ([`Tags`]): what a record is,
//! its caller says. A length is not believed past the end of the text: a value that claims more
//! takes what is left.

// The narrowing casts, allowed in the DSP, are watched where numbers come from outside.
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

/// What stands at one place of an ADIF text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tag<'a> {
    /// A field: its name as written, and its value without the blanks around it.
    Field(&'a str, &'a str),
    /// `<EOR>`: a record ends.
    EndOfRecord,
    /// `<EOH>`: the header ends.
    EndOfHeader,
}

/// The tags of a text, in their order. What stands between them is passed over, and so is a tag
/// that names no length and is neither `<EOR>` nor `<EOH>`.
#[derive(Clone, Debug)]
pub(super) struct Tags<'a> {
    rest: &'a str,
}

impl<'a> Tags<'a> {
    pub(super) fn of(text: &'a str) -> Self {
        Tags { rest: text }
    }
}

impl<'a> Iterator for Tags<'a> {
    type Item = Tag<'a>;

    fn next(&mut self) -> Option<Tag<'a>> {
        loop {
            let (_, after) = self.rest.split_once('<')?;
            let Some((spec, rest)) = after.split_once('>') else {
                self.rest = "";
                return None;
            };
            self.rest = rest;
            let mut parts = spec.split(':');
            let name = parts.next().unwrap_or("").trim();
            if name.eq_ignore_ascii_case("EOR") {
                return Some(Tag::EndOfRecord);
            }
            if name.eq_ignore_ascii_case("EOH") {
                return Some(Tag::EndOfHeader);
            }
            let Some(len) = parts
                .next()
                .and_then(|len| len.trim().parse::<usize>().ok())
            else {
                continue;
            };
            let (value, rest) = self.rest.split_at(value_end(self.rest, len));
            self.rest = rest;
            return Some(Tag::Field(name, value.trim()));
        }
    }
}

/// Where the value of a tag that says `len` ends in `rest`: after `len` characters, or after
/// `len` bytes where that is what its writer counted, and at the end of `rest` when the tag says
/// more than there is.
///
/// ADIF counts characters; some programs count the bytes of UTF-8 text. The two agree for ASCII.
/// Where they differ, the reading after which the next tag starts is the one the writer used.
fn value_end(rest: &str, len: usize) -> usize {
    let by_chars = rest
        .char_indices()
        .nth(len)
        .map_or(rest.len(), |(at, _)| at);
    let ends_cleanly = |end: usize| {
        let after = rest[end..].trim_start();
        after.is_empty() || after.starts_with('<')
    };
    if len < by_chars && rest.is_char_boundary(len) && ends_cleanly(len) && !ends_cleanly(by_chars)
    {
        len
    } else {
        by_chars
    }
}

/// A file's header: the value of its field `wanted`, the first so named, and the tags after its
/// `<EOH>`. `None` for a text with no `<EOH>`: it has no header, whatever fields it holds.
pub(super) fn header<'a>(text: &'a str, wanted: &str) -> Option<(Option<&'a str>, Tags<'a>)> {
    let mut tags = Tags::of(text);
    let mut found = None;
    loop {
        match tags.next()? {
            Tag::Field(name, value) if found.is_none() && name.eq_ignore_ascii_case(wanted) => {
                found = Some(value);
            }
            Tag::Field(..) | Tag::EndOfRecord => {}
            Tag::EndOfHeader => return Some((found, tags)),
        }
    }
}

/// The records among tags: each the fields that an `<EOR>` closes. Fields that none closes are
/// no record: the text broke off inside them. Nor are the fields before an `<EOH>` part of one:
/// they are a header's.
#[derive(Clone, Debug)]
pub(super) struct Records<'a> {
    tags: Tags<'a>,
}

impl<'a> Records<'a> {
    pub(super) fn of(tags: Tags<'a>) -> Self {
        Records { tags }
    }
}

impl<'a> Iterator for Records<'a> {
    type Item = Vec<(&'a str, &'a str)>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut fields = Vec::new();
        loop {
            match self.tags.next()? {
                Tag::Field(name, value) => fields.push((name, value)),
                Tag::EndOfRecord if !fields.is_empty() => return Some(fields),
                Tag::EndOfRecord => {}
                Tag::EndOfHeader => fields.clear(),
            }
        }
    }
}

/// The value of a record's field `name`, written in any case: the first so named.
pub(super) fn field<'a>(record: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    record
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, value)| *value)
}

#[cfg(test)]
pub(super) mod tests {
    use proptest::prelude::*;

    use super::*;

    fn tags(text: &str) -> Vec<Tag<'_>> {
        Tags::of(text).collect()
    }

    /// Something like ADIF from anywhere: fields whose lengths say anything, the tags that end a
    /// record and a header, letters of more than one byte, and whatever else a text may hold.
    pub(in crate::lotw) fn adif_like() -> impl Strategy<Value = String> {
        let field = |len: BoxedStrategy<String>| {
            (
                prop_oneof![
                    "[A-Za-z_]{1,10}",
                    Just("CALL".to_string()),
                    Just("band".to_string()),
                    Just("QSO_DATE".to_string()),
                    Just("TIME_ON".to_string()),
                    Just("QSO_TIME".to_string()),
                    Just("MODE".to_string()),
                    Just("Rec_Type".to_string()),
                    Just("APP_LoTW_NUMREC".to_string()),
                    Just("STATION_CALLSIGN".to_string()),
                ],
                len,
                prop_oneof![
                    "\\PC{0,8}",
                    "[0-9]{0,8}",
                    "[A-Z0-9/]{0,8}",
                    Just("tCONTACT".to_string()),
                    Just("Київ".to_string()),
                ],
            )
                .prop_map(|(name, len, value)| format!("<{name}:{len}>{value}"))
        };
        let piece = prop_oneof![
            field((0usize..12).prop_map(|n| n.to_string()).boxed()),
            // The largest numbers a length reads as: nothing added to one may wrap.
            field(
                (usize::MAX - 64..=usize::MAX)
                    .prop_map(|n| n.to_string())
                    .boxed()
            ),
            field("[0-9]{0,24}(:[A-Za-z0-9])?".boxed()),
            Just("<eor>".to_string()),
            Just("<EOH>".to_string()),
            Just("<APP_LoTW_EOF>".to_string()),
            "\\PC{0,12}",
            "[<>:0-9 \n]{0,8}",
        ];
        prop::collection::vec(piece, 0..16).prop_map(|pieces| pieces.concat())
    }

    #[test]
    fn a_value_is_as_long_as_its_tag_says() {
        assert_eq!(
            tags("junk <comment:7>a <b> c< Call : 6 :E> UR3P <band:0><eor> <eoh>"),
            [
                Tag::Field("comment", "a <b> c"),
                Tag::Field("Call", "UR3P"),
                Tag::Field("band", ""),
                Tag::EndOfRecord,
                Tag::EndOfHeader,
            ],
            "what looks like tags inside a value is the value; a name and a value lose the \
             blanks around them, and what follows a length is not looked at"
        );
        // A tag with no length is passed over, and one that never closes ends the reading.
        assert_eq!(
            tags("<APP_LoTW_EOF><x:y>< EOR ><call:4>UR3P<band:3"),
            [Tag::EndOfRecord, Tag::Field("call", "UR3P")]
        );
        assert_eq!(tags("no tags > here"), []);
    }

    #[test]
    fn a_length_may_count_bytes_or_characters() {
        // "Київ" is four characters and eight bytes.
        let chars = tags("<qth:4>Київ <call:4>UR3P");
        assert_eq!(chars, tags("<qth:8>Київ <call:4>UR3P"));
        assert_eq!(
            chars,
            [Tag::Field("qth", "Київ"), Tag::Field("call", "UR3P")]
        );
        // Counted in characters wherever that reading ends at a tag or at the end.
        assert_eq!(tags("<qth:4>Київ"), [Tag::Field("qth", "Київ")]);
        assert_eq!(tags("<qth:2>Київ"), [Tag::Field("qth", "Ки")]);
        // Neither six bytes nor six characters of this end where a tag starts: the standard's
        // reading stands.
        assert_eq!(
            tags("<qth:6>Київський<call:4>UR3P"),
            [Tag::Field("qth", "Київсь"), Tag::Field("call", "UR3P")]
        );
    }

    #[test]
    fn a_length_that_says_more_than_there_is_takes_what_is_left() {
        assert_eq!(
            tags("<comment:999>all <of:2>it"),
            [Tag::Field("comment", "all <of:2>it")]
        );
        let most = format!("<comment:{}>x<eor>", usize::MAX);
        assert_eq!(tags(&most), [Tag::Field("comment", "x<eor>")]);
    }

    #[test]
    fn a_header_is_what_stands_before_its_end() {
        let file = "LoTW\n<PROGRAMID:4>LoTW<app_lotw_numrec:1>2<APP_LoTW_NUMREC:1>9<eoh>\n\
                    <call:4>UR3P<eor>";
        let (count, after) = header(file, "APP_LoTW_NUMREC").unwrap();
        assert_eq!(count, Some("2"), "the first so named, in any case");
        assert_eq!(
            after.collect::<Vec<_>>(),
            [Tag::Field("call", "UR3P"), Tag::EndOfRecord]
        );
        let (missing, _) = header(file, "ADIF_VER").unwrap();
        assert_eq!(missing, None);
        // No `<EOH>`: no header, though the field is there.
        assert!(header("<ADIF_VER:5>3.1.7<call:4>UR3P<eor>", "ADIF_VER").is_none());
        // A field after the header is not the header's.
        let (late, _) = header("<eoh><ADIF_VER:5>3.1.7", "ADIF_VER").unwrap();
        assert_eq!(late, None);
    }

    #[test]
    fn a_record_is_what_an_eor_closes() {
        let text = "<eor><call:4>UR3P<band:3>20M<eor>\n\n<eor><CALL:5>G7SIR<eor><call:4>CUT ";
        let records: Vec<_> = Records::of(Tags::of(text)).collect();
        assert_eq!(
            records,
            [
                vec![("call", "UR3P"), ("band", "20M")],
                vec![("CALL", "G7SIR")]
            ],
            "an `<eor>` with nothing before it is no record, and neither are fields that none \
             closes"
        );
        assert_eq!(field(&records[0], "BAND"), Some("20M"));
        assert_eq!(field(&records[1], "call"), Some("G7SIR"));
        assert_eq!(field(&records[1], "band"), None);
        assert_eq!(
            field(&[("call", "A"), ("CALL", "B")], "Call"),
            Some("A"),
            "the first so named"
        );
        // A header is no part of the first record.
        let file = "<programid:4>TQSL<call:4>HEAD<eoh><call:5>G7SIR<eor>";
        assert_eq!(
            Records::of(Tags::of(file)).collect::<Vec<_>>(),
            [vec![("call", "G7SIR")]]
        );
    }

    proptest! {
        /// Whatever the text, it reads, and its tags hold no more than the text has.
        #[test]
        fn any_text_reads_as_tags(text in adif_like()) {
            let mut held = 0;
            for tag in Tags::of(&text) {
                if let Tag::Field(name, value) = tag {
                    held += name.len() + value.len();
                    prop_assert_eq!(value, value.trim());
                }
            }
            prop_assert!(held <= text.len());
            let lower = text.to_ascii_lowercase();
            prop_assert!(Records::of(Tags::of(&text)).count() <= lower.matches("eor").count());
            if let Some((_, after)) = header(&text, "APP_LoTW_NUMREC") {
                prop_assert!(lower.contains("eoh"));
                prop_assert!(after.count() < Tags::of(&text).count());
            }
        }
    }
}
