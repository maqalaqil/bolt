use super::*;

fn one(text: &str) -> Instruction {
    let file = Dockerfile::parse(text).unwrap();
    assert_eq!(file.instructions.len(), 1, "{text}");
    file.instructions.into_iter().next().unwrap()
}

fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn lines_join_and_comments_vanish() {
    let run = one("RUN a \\\n  # note\n\n  b \\  \n  && c\n");
    assert_eq!(run.kind, Kind::Run(Words::Shell("a   b   && c".into())));
    assert_eq!(run.line, 1);
    // Two escapes are a literal backslash, not a continuation.
    let file = Dockerfile::parse("RUN echo a\\\\\nRUN b").unwrap();
    assert_eq!(file.instructions.len(), 2);
    assert_eq!(file.instructions[1].line, 2);
    let file = Dockerfile::parse("# escape=`\nRUN a `\nb\nCOPY c:\\x y").unwrap();
    assert_eq!(
        file.instructions[0].kind,
        Kind::Run(Words::Shell("a b".into()))
    );
    assert_eq!(file.instructions.len(), 2);
}

#[test]
fn directives_stop_at_the_first_other_line() {
    let file = Dockerfile::parse("# syntax = docker/dockerfile:1\n# escape=`\nFROM a").unwrap();
    assert_eq!(file.syntax.as_deref(), Some("docker/dockerfile:1"));
    assert_eq!(file.escape, '`');
    let file = Dockerfile::parse("# a comment\n# syntax=x\nFROM a").unwrap();
    assert_eq!(file.syntax, None);
    assert!(Dockerfile::parse("# escape=x\nFROM a").is_err());
}

#[test]
fn both_command_forms_and_quoted_words() {
    assert_eq!(
        one(r#"CMD ["a b", "c"]"#).kind,
        Kind::Cmd(Words::Exec(vec!["a b".into(), "c".into()]))
    );
    assert_eq!(
        one("RUN [ -f /x ] && y").kind,
        Kind::Run(Words::Shell("[ -f /x ] && y".into()))
    );
    assert_eq!(
        one(r#"ENV A=1 B="two words" C=a\ b"#).kind,
        Kind::Env(owned(&[("A", "1"), ("B", "\"two words\""), ("C", "a\\ b")]))
    );
    assert_eq!(
        one("env OLD  the rest = x").kind,
        Kind::Env(owned(&[("OLD", "the rest = x")]))
    );
    assert_eq!(
        one(r#"COPY ["a b", "c/"]"#).kind,
        Kind::Copy {
            add: false,
            sources: vec!["a b".into()],
            target: "c/".into()
        }
    );
    assert_eq!(
        one("FROM --platform=$BUILDPLATFORM golang:1 As Build").kind,
        Kind::From {
            image: "golang:1".into(),
            name: Some("build".into())
        }
    );
}

#[test]
fn flags_end_at_the_first_plain_word() {
    let copy = one(r#"COPY --from=build --chown="a:b" --link x --y"#);
    assert_eq!(copy.flag("from").unwrap(), Some("build"));
    assert_eq!(copy.flag("chown").unwrap(), Some("a:b"));
    assert!(copy.switch("link").unwrap());
    assert!(copy.allow(&["from", "chown"]).is_err());
    assert!(matches!(copy.kind, Kind::Copy { ref target, .. } if target == "--y"));
    let check = one("HEALTHCHECK --interval=5s --retries=2 CMD curl -f x");
    assert!(matches!(
        check.kind,
        Kind::Healthcheck(Health::Check { ref options, .. }) if options.len() == 2
    ));
}

#[test]
fn heredocs_keep_their_content() {
    let run = one("RUN <<EOF\necho \"$A\"\n# kept\n\nEOF\n");
    assert_eq!(run.heredocs[0].content, "echo \"$A\"\n# kept\n\n");
    assert!(run.heredocs[0].expand);
    let file = Dockerfile::parse("COPY <<-'A' <<B /x/\n\t\tone\n\tA\ntwo\nB\nRUN c").unwrap();
    let copy = &file.instructions[0];
    assert_eq!(copy.heredocs[0].content, "\t\tone\n");
    assert_eq!(copy.heredocs[0].text(), "one\n");
    assert!(!copy.heredocs[0].expand);
    assert_eq!(copy.heredocs[1].content, "two\n");
    assert_eq!(file.instructions[1].line, 6);
    // Arithmetic and here-strings belong to the shell.
    assert!(one("RUN echo $((1<<2)); cat <<<x").heredocs.is_empty());
    assert!(Dockerfile::parse("RUN <<EOF\nx").is_err());
}

#[test]
fn malformed_instructions_are_errors() {
    for text in [
        "",
        "# only a comment",
        "FROM",
        "FROM a b",
        "FROM a AS 1x",
        "COPY a",
        "ENV",
        "ENV A",
        "ENV A=1 B",
        "ARG 1x=2",
        "SHELL /bin/sh",
        "BOGUS x",
        "ONBUILD FROM x",
        "ONBUILD BOGUS",
        "HEALTHCHECK maybe",
        "HEALTHCHECK --nope=1 CMD x",
    ] {
        assert!(Dockerfile::parse(text).is_err(), "{text}");
    }
}
