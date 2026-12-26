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

#[test]
fn buffers_swap_and_reuse_owned_and_foreign_sources() {
    let mut buffers = gix_utils::Buffers {
        src: b"old".to_vec(),
        dest: b"new".to_vec(),
    };
    buffers.swap();
    assert_eq!(buffers.src, b"new");
    assert_eq!(buffers.dest, b"old");
    buffers.clear();
    assert!(buffers.src.is_empty() && buffers.dest.is_empty());

    {
        let mut foreign = buffers.use_foreign_src(b"input");
        let (src, dest) = foreign.src_and_dest();
        assert_eq!(src, b"input");
        dest.extend_from_slice(b"first");
        foreign.swap();
        assert!(foreign.ro_src.is_none());
        let (src, dest) = foreign.src_and_dest();
        assert_eq!(src, b"first");
        assert!(dest.is_empty());
        dest.extend_from_slice(b"second");
        foreign.swap();
        assert_eq!(foreign.src_and_dest().0, b"second");
        assert!(foreign.src_and_dest().1.is_empty());
    }
    assert_eq!(buffers.src, b"second");
}

#[test]
fn chunks_include_the_remainder_and_stop_at_end() {
    let mut chunks = gix_utils::iter::Chunks {
        inner: 0..5,
        size: 2,
    };
    assert_eq!(chunks.next(), Some(vec![0, 1]));
    assert_eq!(chunks.next(), Some(vec![2, 3]));
    assert_eq!(chunks.next(), Some(vec![4]));
    assert_eq!(chunks.next(), None);
    let mut empty = gix_utils::iter::Chunks {
        inner: 0..0,
        size: 3,
    };
    assert_eq!(empty.next(), None);
}

#[test]
fn interrupt_iterators_stop_and_report_once() {
    use gix_utils::interrupt::{Iter, IterWithErr};
    use std::sync::atomic::{AtomicBool, Ordering};

    let flag = AtomicBool::new(false);
    let mut iter = Iter::new(0..3, &flag);
    let mut fallible = IterWithErr::new(0..3, || "interrupted", &flag);
    assert_eq!(iter.next(), Some(0));
    assert_eq!(fallible.next(), Some(Ok(0)));
    flag.store(true, Ordering::Relaxed);
    assert_eq!(iter.next(), None);
    assert_eq!(fallible.next(), Some(Err("interrupted")));
    flag.store(false, Ordering::Relaxed);
    assert_eq!(fallible.next(), None);
    assert_eq!(iter.next(), Some(1));

    let mut completed = IterWithErr::new(0..1, || "interrupted", &flag);
    assert_eq!(completed.next(), Some(Ok(0)));
    assert_eq!(completed.next(), None);
    flag.store(true, Ordering::Relaxed);
    assert_eq!(completed.next(), None);
}

#[test]
fn interrupt_io_checks_reads_and_writes_but_allows_flush() {
    use gix_utils::interrupt::{Read, Write};
    use std::{
        io::{BufRead, Read as _, Seek, SeekFrom, Write as _},
        sync::atomic::{AtomicBool, Ordering},
    };

    let flag = AtomicBool::new(false);
    let mut reader = Read {
        inner: &b"abc"[..],
        should_interrupt: &flag,
    };
    let mut output = [0; 1];
    assert_eq!(reader.read(&mut output).unwrap(), 1);
    assert_eq!(output, *b"a");
    assert_eq!(reader.fill_buf().unwrap(), b"bc");
    reader.consume(1);
    let mut writer = Write {
        inner: std::io::Cursor::new(Vec::new()),
        should_interrupt: &flag,
    };
    assert_eq!(writer.write(b"ab").unwrap(), 2);
    flag.store(true, Ordering::Relaxed);
    assert_eq!(
        reader.read(&mut output).unwrap_err().kind(),
        ErrorKind::Other
    );
    assert_eq!(writer.write(b"c").unwrap_err().kind(), ErrorKind::Other);
    writer.flush().unwrap();
    assert_eq!(writer.seek(SeekFrom::Start(0)).unwrap(), 0);
    assert_eq!(writer.inner.into_inner(), b"ab");
}

#[test]
fn pipe_reads_chunks_buffers_errors_and_end_of_stream() {
    use gix_utils::io::pipe::unidirectional;
    use std::io::{BufRead, Read, Write};

    let (mut writer, mut reader) = unidirectional(5);
    assert_eq!(reader.read(&mut []).unwrap(), 0);
    writer.write_all(b"abc").unwrap();
    writer.write_all(b"def").unwrap();
    writer.flush().unwrap();
    writer
        .channel
        .send(Err(std::io::Error::other("pipe error")))
        .unwrap();
    writer.write_all(b"ghi").unwrap();
    drop(writer);
    let mut first = [0; 4];
    assert_eq!(reader.read(&mut first).unwrap(), 4);
    assert_eq!(&first, b"abcd");
    assert_eq!(reader.fill_buf().unwrap(), b"ef");
    reader.consume(99);
    assert_eq!(
        reader.read(&mut first).unwrap_err().kind(),
        ErrorKind::Other
    );
    assert_eq!(reader.read(&mut first).unwrap(), 3);
    assert_eq!(&first[..3], b"ghi");
    assert!(reader.fill_buf().unwrap().is_empty());
    assert_eq!(reader.read(&mut first).unwrap(), 0);

    let (mut writer, reader) = unidirectional(1);
    drop(reader);
    assert_eq!(
        writer.write(b"lost").unwrap_err().kind(),
        ErrorKind::BrokenPipe
    );
}
