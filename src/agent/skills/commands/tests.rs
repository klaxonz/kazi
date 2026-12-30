use super::*;
use crate::agent::skills::model_catalog;

fn install(root: &Path, name: &str, text: impl AsRef<[u8]>) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(&path).unwrap();
    let file = path.join("SKILL.md");
    fs::write(&file, text).unwrap();
    file
}

#[test]
fn project_global_duplicates_and_nested_projects_require_explicit_selection() {
    let home = crate::agent::tests::scratch().join("skills-resolution");
    let global = home.join("global");
    let outer = home.join("project");
    let inner = home.join("nested");
    install(&global, "release", "shared");
    install(&outer, "release", "project");
    let dirs = vec![
        (global, Scope::Global),
        (outer, Scope::Project),
        (inner.clone(), Scope::Project),
    ];
    let options = || qualify(scan(dirs.clone()));
    let error = select(options(), "skill:release").unwrap_err();
    assert!(error.contains("/skill:project:release") && error.contains("/skill:global:release"));
    assert_eq!(
        select(options(), "/skill:global:release").unwrap().body,
        "shared"
    );
    assert_eq!(
        select(options(), "skill:project:release").unwrap().body,
        "project"
    );
    install(&inner, "release", "nested");
    assert!(select(options(), "skill:project:release")
        .unwrap_err()
        .contains("Ambiguous"));
    assert_eq!(
        select(options(), "/skill:project:1:release").unwrap().body,
        "nested"
    );
    assert_eq!(
        select(options(), "/skill:project:2:release").unwrap().body,
        "project"
    );
    assert_eq!(model_catalog(scan(dirs))[0].body, "nested");
}

#[test]
fn direct_commands_and_automatic_loading_respect_their_own_front_matter_flags() {
    let root = crate::agent::tests::scratch().join("skill-flags");
    install(
        &root,
        "manual",
        "---\ndisable-model-invocation: true\n---\nManual body",
    );
    install(
        &root,
        "auto",
        "---\nuser-invocable: false\n---\nAutomatic body",
    );
    install(
        &root,
        "neither",
        "---\nuser-invocable: false\ndisable-model-invocation: true\n---\nNo entry",
    );
    install(&root, "unsafe verb", "no");
    let all = scan(vec![(root, Scope::Project)]);
    let user = qualify(all.clone());
    assert_eq!(user.len(), 1);
    assert_eq!(user[0].command, "/skill:manual");
    let model = model_catalog(all);
    assert_eq!(model.len(), 1);
    assert_eq!(model[0].name, "auto");
}

#[test]
fn resolve_reads_the_current_installation_and_fails_closed_on_incomplete_content() {
    let cwd = crate::agent::tests::scratch().join("direct-invalid");
    let skills = cwd.join(".kazi/skills");
    let name = "kazi-skill-load-45";
    let verb = format!("/skill:{name}");
    let file = install(&skills, name, "version one");
    let preview = resolve(&cwd, &verb).unwrap();
    fs::write(&file, "version two").unwrap();
    assert_ne!(preview, resolve(&cwd, &verb).unwrap());
    for (raw, expected) in [
        (vec![255], "UTF-8"),
        (b"---\ndescription: unclosed\n".to_vec(), "Incomplete"),
        (
            b"---\nuser-invocable: possibly\n---\nbody".to_vec(),
            "Invalid",
        ),
        (b"---\nname: none\n---\n \n".to_vec(), "Empty"),
        (vec![b'a'; MAX_BODY_CHARS + 1], "too large"),
    ] {
        fs::write(&file, raw).unwrap();
        assert!(resolve(&cwd, &verb).unwrap_err().contains(expected));
    }
    fs::remove_file(&file).unwrap();
    assert!(resolve(&cwd, &verb).unwrap_err().contains("Cannot read"));
    fs::remove_dir(file.parent().unwrap()).unwrap();
    assert!(resolve(&cwd, &verb).unwrap_err().contains("unavailable"));
}

#[test]
fn arguments_preserve_free_text_and_support_enums_in_hints_lists_and_maps() {
    let skill = fixture("release", "\u{feff}---\r\ndescription: \"Prepare a release\"\r\nargument-hint: [check|publish] <file>\r\n---\r\nUse $ARGUMENTS literally.", Scope::Project);
    assert_eq!(skill.description, "Prepare a release");
    assert_eq!(skill.suggestions("ch"), ["check"]);
    assert!(skill.suggestions("check").is_empty());
    let args = "只检查 0.33.0\n@src/main.rs:3-4";
    let request = skill.task(args);
    assert!(request.starts_with("# User-selected skill: /skill:release\nSource: Project"));
    assert!(request.contains("Use $ARGUMENTS literally."));
    assert!(request.ends_with(args));
    for defs in [
        "arguments:\n  - name: mode\n    choices: [check, publish]\n  - name: target\n    enum: [dev, prod]",
        "parameters:\n  mode: [check, publish]\n  target:\n    options:\n      - dev\n      - prod",
        "args: [{name: mode, choices: [check, publish]}, {name: target, enum: [dev, prod]}]",
    ] {
        let c = fixture("x", &format!("---\n{defs}\n---\nbody"), Scope::Global);
        assert_eq!(c.error, None);
        assert_eq!(c.suggestions(""), ["check", "publish"]);
        assert_eq!(c.suggestions("check p"), ["check prod"]);
        assert_eq!(c.suggestions("\"ad hoc\"  d"), ["\"ad hoc\"  dev"]);
        assert!(c.suggestions("中文文本").is_empty());
    }
}
