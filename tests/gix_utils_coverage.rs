use std::{borrow::Cow, io::ErrorKind, path::Path};

use gix_utils::{
    decode::leb64_from_read,
    str::{precompose, precompose_path},
};

#[test]
fn precompose_strings_cover_normalization_and_fallbacks() {
    for input in ["ascii", "é", "😀", "a\u{308}😀"] {
        assert!(matches!(precompose(input.into()), Cow::Borrowed(value) if value == input));
    }
    for (input, expected) in [
        ("a\u{308}", "ä"),
        ("e\u{301}/a\u{308}", "é/ä"),
        ("\u{301}a\u{308}", "\u{301}ä"),
        ("a\u{315}\u{300}", "a\u{315}\u{300}"),
        ("é\u{301}", "é\u{301}"),
    ] {
        assert_eq!(precompose(input.into()), expected);
    }
}

#[test]
fn precompose_paths_normalizes_only_eligible_components() {
    for (input, expected) in [
        ("plain", "plain"),
        ("😀/plain", "😀/plain"),
        ("😀/a\u{308}/e\u{301}", "😀/ä/é"),
        ("a\u{308}/😀/e\u{301}", "ä/😀/é"),
        ("a\u{308}😀/e\u{301}/plain", "a\u{308}😀/é/plain"),
        ("e\u{301}/plain", "é/plain"),
    ] {
        assert_eq!(
            precompose_path(Path::new(input).into()).as_ref(),
            Path::new(expected)
        );
    }
}

#[test]
fn decode_variable_length_values_and_truncated_input() {
    assert_eq!(leb64_from_read(&[0x00][..]).unwrap(), (0, 1));
    assert_eq!(leb64_from_read(&[0x7f][..]).unwrap(), (127, 1));
    let mut input = &[0x81, 0x01, 0x23][..];
    assert_eq!(leb64_from_read(&mut input).unwrap(), (257, 2));
    assert_eq!(input, &[0x23]);
    assert_eq!(leb64_from_read(&[0x80, 0x80, 0][..]).unwrap(), (16512, 3));
    for input in [&[][..], &[0x80][..]] {
        assert_eq!(
            leb64_from_read(input).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
    }
}
