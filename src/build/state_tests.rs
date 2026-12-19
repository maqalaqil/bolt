use super::{super::dockerfile::Dockerfile, *};

// The expected texts and settings come from an image that Docker 29 built
// from the same instructions.
fn steps(text: &str, given: &[(&str, &str)]) -> Result<(State, Vec<Step>)> {
    let mut env = Env::default();
    for (name, value) in given {
        env.set(name, value);
    }
    let mut globals = Env::default();
    globals.set("G", "glob");
    let mut state = State::new(None, '\\');
    let steps = Dockerfile::parse(text)?
        .instructions
        .iter()
        .map(|step| state.apply(step, &env, &globals))
        .collect::<Result<_>>()?;
    Ok((state, steps))
}

fn run(step: &Step) -> &Run {
    match &step.action {
        Action::Run(run) => run,
        other => panic!("expected RUN, got {other:?}"),
    }
}

#[test]
fn arguments_and_environment_follow_docker() {
    let (state, steps) = steps(
        "ENV A=env\nARG A=arg\nRUN one\nARG G\nARG N\nARG H=own\nENV A=two B=$A C=\"x y\"\n\
         ARG B=later\nRUN two",
        &[("HTTP_PROXY", "http://p"), ("unused", "1")],
    )
    .unwrap();
    assert_eq!(run(&steps[2]).env.get("A"), Some("arg"));
    assert_eq!(steps[2].history, "RUN |1 A=arg /bin/sh -c one # buildkit");
    assert_eq!(steps[3].history, "ARG G=glob");
    assert_eq!(steps[4].history, "ARG N");
    assert_eq!(steps[6].history, "ENV A=two B=arg C=x y");
    assert_eq!(
        steps[8].history,
        "RUN |5 A=two G=glob N= H=own B=later /bin/sh -c two # buildkit"
    );
    let last = run(&steps[8]);
    assert_eq!(last.env.get("B"), Some("later"));
    assert_eq!(last.env.get("N"), None);
    assert_eq!(last.hidden, [("HTTP_PROXY".into(), "http://p".into())]);
    assert_eq!(
        state.config["Env"],
        json!([format!("PATH={PATH}"), "A=two", "B=arg", "C=x y"])
    );
    let (_, steps) = self::steps("ARG H=own\nRUN x", &[("H", "given")]).unwrap();
    assert_eq!(run(&steps[1]).env.get("H"), Some("given"));
}

#[test]
fn settings_and_history_follow_docker() {
    let (state, steps) = steps(
        "LABEL l1=v \"l 2\"='q $A'\nWORKDIR /w/deep\nWORKDIR rel\nUSER nobody\nVOLUME /vol\n\
         EXPOSE 80 53/udp 90-91\nCMD echo hi\nENTRYPOINT [\"/bin/echo\"]\n\
         HEALTHCHECK --interval=5s --timeout=1m30s CMD true\nSTOPSIGNAL 9\n\
         SHELL [\"/bin/sh\",\"-ec\"]\nRUN true\nMAINTAINER me\nONBUILD RUN x",
        &[],
    )
    .unwrap();
    let history: Vec<&str> = steps.iter().map(|step| step.history.as_str()).collect();
    assert_eq!(
        history,
        [
            "LABEL l1=v l 2=q $A",
            "WORKDIR /w/deep",
            "WORKDIR /w/deep/rel",
            "USER nobody",
            "VOLUME [/vol]",
            "EXPOSE 53/udp 80/tcp 90/tcp 91/tcp",
            "CMD [\"/bin/sh\" \"-c\" \"echo hi\"]",
            "ENTRYPOINT [\"/bin/echo\"]",
            "HEALTHCHECK {Test:[CMD-SHELL true] Interval:5s Timeout:1m30s StartPeriod:0s StartInterval:0s Retries:0}",
            "STOPSIGNAL 9",
            "SHELL [/bin/sh -ec]",
            "RUN /bin/sh -ec true # buildkit",
            "MAINTAINER me",
            "",
        ]
    );
    assert_eq!(state.config["WorkingDir"], "/w/deep/rel");
    assert_eq!(state.config["Cmd"], json!(["/bin/sh", "-c", "echo hi"]));
    assert_eq!(
        state.config["Healthcheck"],
        json!({"Test":["CMD-SHELL","true"],"Interval":5_000_000_000i64,"Timeout":90_000_000_000i64})
    );
    assert_eq!(state.author.as_deref(), Some("me"));
}

#[test]
fn an_entrypoint_clears_only_an_inherited_command() {
    let base = json!({"Cmd":["old"],"Env":["PATH=/bin"],"OnBuild":["RUN x"]});
    let mut state = State::new(Some(&base), '\\');
    assert!(!state.config.contains_key("OnBuild"));
    for step in Dockerfile::parse("ENTRYPOINT [\"a\"]")
        .unwrap()
        .instructions
    {
        state
            .apply(&step, &Env::default(), &Env::default())
            .unwrap();
    }
    assert!(!state.config.contains_key("Cmd"));
    assert_eq!(state.config["Env"], json!(["PATH=/bin"]));
}

#[test]
fn copies_resolve_paths_and_inline_files() {
    let (_, steps) = steps(
        "WORKDIR /w\nCOPY --chown=1:2 --chmod=640 a b c/\nENV X=1\nCOPY <<A <<'B' /d/\n$X\nA\n$X\nB\nADD x .",
        &[],
    )
    .unwrap();
    assert_eq!(
        steps[1].history,
        "COPY --chown=1:2 --chmod=640 a b c/ # buildkit"
    );
    let copies: Vec<&Copy> = steps
        .iter()
        .filter_map(|step| match &step.action {
            Action::Copy(copy) => Some(copy),
            _ => None,
        })
        .collect();
    assert_eq!(copies[0].target, "/w/c/");
    assert_eq!(
        copies[1].inline,
        [("A".into(), "1\n".into()), ("B".into(), "$X\n".into())]
    );
    assert_eq!(copies[2].target, "/w/");
}

#[test]
fn heredoc_commands_reach_the_shell() {
    let (_, steps) = steps(
        "RUN <<-EOF\n\techo one\nEOF\nRUN cat <<'X' > /f\n$A\nX\n",
        &[],
    )
    .unwrap();
    assert_eq!(run(&steps[0]).args[2], "echo one\n");
    assert_eq!(run(&steps[1]).args[2], "cat <<'X' > /f\n$A\nX");
    let (_, steps) = self::steps("RUN <<A\n#!/bin/x\ny\nA", &[]).unwrap();
    let step = run(&steps[0]);
    let (path, script) = step.script.as_ref().unwrap();
    assert!(step.args.contains(path), "{step:?}");
    assert_eq!(script, "#!/bin/x\ny\n");
}

#[test]
fn unsupported_and_invalid_steps_differ() {
    for text in [
        "RUN --device=x y",
        "ADD --checksum=sha512:0 https://example.com/x /",
    ] {
        let error = steps(text, &[]).err().unwrap();
        assert!(error.is::<Unsupported>(), "{text}: {error:#}");
    }
    for text in [
        "RUN --nope x",
        "COPY a b c",
        "EXPOSE 0",
        "EXPOSE 9-1",
        "STOPSIGNAL NOPE",
        "HEALTHCHECK --interval=x CMD y",
        "ADD --from=x a b",
        "COPY --unpack a b",
        "COPY --exclude a b",
        "ADD --checksum=main https://example.com/x.git /",
        "ADD --checksum=sha256:0 https://example.com/x /",
        "ADD --checksum=sha256:0000000000000000000000000000000000000000000000000000000000000000 x /",
        "USER $NONE",
    ] {
        let error = steps(text, &[]).err().unwrap();
        assert!(!error.is::<Unsupported>(), "{text}");
    }
}

#[test]
fn the_root_directory_needs_no_layer() {
    let (state, steps) = steps("WORKDIR /w\nWORKDIR /", &[]).unwrap();
    assert_eq!(steps[0].action, Action::Workdir("/w".into()));
    assert_eq!(steps[1].action, Action::None);
    assert_eq!(steps[1].history, "WORKDIR /");
    assert_eq!(state.config["WorkingDir"], "/");
}

#[test]
fn copy_filters_and_addresses_are_parsed() {
    let digest = "0123456789abcdef".repeat(4);
    let text = format!(
        "ENV E=txt\nCOPY --chmod=1 --parents --exclude=*.$E --exclude=b a /x/\n\
         ADD --checksum=sha256:{digest} --unpack=false https://h.example/x?y#z /x"
    );
    let (_, steps) = steps(&text, &[]).unwrap();
    let Action::Copy(copy) = &steps[1].action else {
        panic!();
    };
    assert!(copy.parents && copy.unpack.is_none());
    assert_eq!(copy.exclude, ["*.txt", "b"]);
    assert_eq!(
        steps[1].history,
        "COPY --parents --chmod=1 a /x/ # buildkit"
    );
    let Action::Copy(add) = &steps[2].action else {
        panic!();
    };
    assert_eq!(add.checksum.as_deref(), Some(digest.as_str()));
    assert_eq!(add.unpack, Some(false));
    assert_eq!(
        steps[2].history,
        "ADD https://h.example/x?y#z /x # buildkit"
    );
}
