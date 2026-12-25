use std::{borrow::Cow, ffi::OsStr, path::Path};

use crate::{btoi, str};

#[test]
fn integer_boundaries_and_error_precedence() {
    assert_eq!(btoi::to_unsigned_with_radix::<u8>(b"fF", 16), Ok(255));
    assert_eq!(btoi::to_signed::<i32>(b"-2147483648"), Ok(i32::MIN));
    assert_eq!(btoi::to_signed::<i32>(b"+2147483647"), Ok(i32::MAX));
    for (input, expected) in [
        (&b"-"[..], "cannot parse integer without digits"),
        (b"-2147483649", "number too small to fit in target type"),
        (b"21474836480x", "number too large to fit in target type"),
        (b"2147483648x", "number too large to fit in target type"),
        (b"2147483647x", "invalid digit found in slice"),
    ] {
        assert_eq!(btoi::to_signed::<i32>(input).unwrap_err().to_string(), expected);
    }
}

#[test]
fn precompose_preserves_unchanged_strings_and_isolates_path_components() {
    let decomposed = "a\u{0308}";
    assert_eq!(str::precompose(decomposed.into()), "ä");
    assert!(matches!(str::precompose("ä".into()), Cow::Borrowed("ä")));
    let mixed = "😀/a\u{0308}/plain";
    assert!(matches!(str::precompose(mixed.into()), Cow::Borrowed(_)));
    assert_eq!(str::precompose_path(Path::new(mixed).into()).as_ref(), Path::new("😀/ä/plain"));
    assert_eq!(str::precompose_os_string(OsStr::new(decomposed).into()).as_ref(), OsStr::new("ä"));
}

#[cfg(feature = "bstr")]
#[test]
fn precompose_bstr_leaves_invalid_utf8_borrowed() {
    use bstr::ByteSlice;

    let invalid = b"\xffa\xcc\x88".as_bstr();
    assert!(matches!(str::precompose_bstr(invalid.into()), Cow::Borrowed(s) if s == invalid));
    assert_eq!(
        str::precompose_bstr("a\u{0308}".as_bytes().as_bstr().into()).as_ref(),
        "ä".as_bytes().as_bstr()
    );
}

#[test]
fn decode_consumes_only_the_encoded_number() {
    let mut input = &[0x81, 0x01, 0x23][..];
    assert_eq!(crate::decode::leb64_from_read(&mut input).unwrap(), (257, 2));
    assert_eq!(input, &[0x23]);
    assert_eq!(
        crate::decode::leb64_from_read(&[0x80][..]).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
}

#[cfg(feature = "io-pipe")]
#[test]
fn pipe_distinguishes_empty_messages_from_eof_and_errors() {
    use std::io::{BufRead, Error, Read, Write};

    let (mut writer, mut reader) = crate::io::pipe::unidirectional(4);
    writer.channel.send(Ok(Default::default())).unwrap();
    writer.channel.send(Ok(Default::default())).unwrap();
    writer.write_all(b"ab").unwrap();
    writer.channel.send(Err(Error::other("sent error"))).unwrap();
    drop(writer);

    assert!(reader.fill_buf().unwrap().is_empty());
    let mut output = [0; 2];
    assert_eq!(reader.read(&mut output).unwrap(), 2);
    assert_eq!(&output, b"ab");
    assert_eq!(reader.fill_buf().unwrap_err().to_string(), "sent error");
    assert_eq!(reader.read(&mut output).unwrap(), 0);
}
