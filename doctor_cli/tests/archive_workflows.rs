use std::fs;
use std::path::{Path, PathBuf};

fn template_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("templates")
        .join("archive")
}

fn read_template(relative: &str) -> String {
    let path = template_root().join(relative);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

fn job_block<'a>(workflow: &'a str, job: &str) -> &'a str {
    let marker = format!("\n  {job}:\n");
    let start = workflow
        .find(&marker)
        .unwrap_or_else(|| panic!("missing job {job}"))
        + 1;
    let rest = &workflow[start..];
    let mut offset = 0usize;
    for (index, line) in rest.split_inclusive('\n').enumerate() {
        if index > 0 {
            let trimmed = line.trim_end_matches(['\r', '\n']);
            let indent = trimmed.len() - trimmed.trim_start_matches(' ').len();
            if indent == 2 && trimmed.ends_with(':') {
                let name = &trimmed[2..trimmed.len() - 1];
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
                {
                    return &rest[..offset];
                }
            }
        }
        offset += line.len();
    }
    rest
}

#[test]
fn archive_workflow_templates_exist_and_are_yaml_without_tabs() {
    for relative in [
        ".github/workflows/validate.yml",
        ".github/workflows/sync-translate.yml",
        ".github/workflows/deploy-pages.yml",
        ".gitignore",
    ] {
        let text = read_template(relative);
        assert!(!text.trim().is_empty(), "{relative} is empty");
        assert!(!text.contains('\t'), "{relative} contains a tab");
        assert!(
            !text.contains("REPLACE_WITH_") || relative.ends_with(".yml"),
            "unexpected placeholder in {relative}"
        );
    }
}

#[test]
fn validate_workflow_is_read_only_secret_free_and_checks_strict_maps_and_site() {
    let workflow = read_template(".github/workflows/validate.yml");
    assert!(workflow.contains("name: validate"));
    assert!(workflow.contains("pull_request:"));
    for path in [
        "catalog.toml",
        "manual/**",
        "projects/**",
        "crates/**/units.jsonl",
        "crates/**/auto.jsonl",
    ] {
        assert!(
            workflow.contains(&format!("\"{path}\"")),
            "validate paths filter is missing {path}"
        );
    }
    assert!(workflow.contains("permissions:\n  contents: read"));
    assert!(!workflow.contains("contents: write"));
    assert!(!workflow.contains("pages: write"));
    assert!(!workflow.contains("id-token: write"));

    assert!(workflow.contains("actions/cache/restore@v4"));
    assert!(
        !workflow.contains("actions/cache@"),
        "validate must not save caches"
    );
    assert!(
        !workflow.contains("actions/cache/save"),
        "validate must not save caches"
    );
    let restore_count = workflow.matches("actions/cache/restore@v4").count();
    assert!(restore_count >= 2, "expected source and site cache restore");

    assert!(!workflow.contains("secrets."));
    assert!(!workflow.contains("OPENAI_API_KEY"));
    assert!(!workflow.contains("archive translate"));
    assert!(!workflow.contains("--backend"));
    assert!(!workflow.contains("git push"));
    assert!(!workflow.contains("git commit"));
    assert!(!workflow.contains("git add"));

    assert!(workflow.contains("archive status"));
    assert!(workflow.contains("archive map"));
    assert!(workflow.contains("--strict"));
    assert!(workflow.contains("archive review list"));
    assert!(workflow.contains("archive site build"));
    assert!(workflow.contains("check-html"));
    assert!(workflow.contains("--base-path"));
    assert!(workflow.contains("RUSTDOCTOR_PATCHED_RUSTDOC"));
    assert!(workflow.contains("RUST_TOOLCHAIN: nightly-2026-11-20"));
}

#[test]
fn sync_translate_workflow_separates_jobs_secrets_and_commit_safeguards() {
    let workflow = read_template(".github/workflows/sync-translate.yml");
    assert!(workflow.contains("name: sync-translate"));
    assert!(workflow.contains("schedule:"));
    assert!(workflow.contains("workflow_dispatch:"));
    assert!(
        workflow.contains("concurrency:\n  group: rustdoctor-sync\n  cancel-in-progress: false")
    );
    assert!(workflow.contains("permissions:\n  contents: read"));

    let generate = job_block(&workflow, "generate");
    let translate = job_block(&workflow, "translate");
    let commit = job_block(&workflow, "commit");
    let build_site = job_block(&workflow, "build-site");
    let deploy = job_block(&workflow, "deploy");

    // Only the translate job references the model API key.
    assert_eq!(
        workflow.matches("secrets.").count(),
        1,
        "only the translate job may reference secrets"
    );
    assert!(translate.contains("secrets.OPENAI_API_KEY"));
    for (name, block) in [
        ("generate", generate),
        ("commit", commit),
        ("build-site", build_site),
        ("deploy", deploy),
    ] {
        assert!(
            !block.contains("secrets."),
            "{name} must not reference secrets"
        );
        assert!(
            !block.contains("OPENAI_API_KEY"),
            "{name} must not receive the model key"
        );
    }
    assert!(
        !generate.contains("archive translate"),
        "generate must not call the model"
    );
    assert!(!build_site.contains("archive translate"));
    assert!(!deploy.contains("archive translate"));
    assert!(!commit.contains("archive translate"));

    // Generate only acquires sources/units; translate only consumes data and
    // calls the CLI, without running Cargo on third-party archive crates.
    assert!(generate.contains("archive update"));
    assert!(generate.contains("archive sync"));
    assert!(translate.contains("archive translate"));
    assert!(translate.contains("download-artifact@v4"));
    assert!(
        !translate.contains("archive sync") && !translate.contains("archive update"),
        "translate must not build third-party crates"
    );

    // Commit uses minimal write permission, a bot identity, rebase, and an
    // explicit allowlist that excludes manual/ and force pushes.
    assert!(commit.contains("permissions:\n      contents: write"));
    assert!(!commit.contains("pages: write"));
    assert!(commit.contains("github-actions[bot]"));
    assert!(commit.contains("git pull --rebase"));
    assert!(commit.contains("git push origin"));
    assert!(!commit.contains("--force"));
    assert!(!commit.contains("push -f"));
    assert!(!commit.contains("push --force"));
    assert!(commit.contains("catalog.toml"));
    assert!(commit.contains("projects/*/manifest.json"));
    assert!(commit.contains("projects/*/Cargo.lock"));
    assert!(commit.contains("crates/**/units.jsonl"));
    assert!(commit.contains("crates/**/auto.jsonl"));
    assert!(commit.contains("refusing to commit changes under manual/"));
    assert!(commit.contains("grep -E '^manual/'"));
    assert!(commit.contains("git diff --cached --quiet"));
    assert!(commit.contains("exit 0"));

    // Build-site and deploy use the official Pages actions with isolated
    // permissions and per-crate HTML caching.
    assert!(build_site.contains("actions/configure-pages@v5"));
    assert!(build_site.contains("actions/upload-pages-artifact@v4"));
    assert!(build_site.contains("archive site build"));
    assert!(build_site.contains("check-html"));
    assert!(build_site.contains("--base-path"));
    assert!(build_site.contains("archive/target/site-cache"));
    assert!(build_site.contains("projects/*/manifest.json"));
    assert!(build_site.contains("crates/**/units.jsonl"));
    assert!(!build_site.contains("contents: write"));
    assert!(!build_site.contains("pages: write"));

    assert!(deploy.contains("needs: build-site"));
    assert!(deploy.contains("environment:\n      name: github-pages"));
    assert!(deploy.contains("pages: write"));
    assert!(deploy.contains("id-token: write"));
    assert!(deploy.contains("actions/deploy-pages@v4"));
    assert!(!deploy.contains("contents: write"));

    assert!(workflow.contains("RUST_TOOLCHAIN: nightly-2026-11-20"));
    assert!(workflow.contains("RUSTDOCTOR_PATCHED_RUSTDOC"));
    assert!(workflow.contains("RUSTDOCTOR_REF: REPLACE_WITH_"));
}

#[test]
fn deploy_pages_workflow_only_builds_and_deploys_without_models_or_secrets() {
    let workflow = read_template(".github/workflows/deploy-pages.yml");
    assert!(workflow.contains("name: deploy-pages"));
    assert!(workflow.contains("push:"));
    assert!(workflow.contains("branches:\n      - main"));
    assert!(workflow.contains("workflow_dispatch:"));
    assert!(workflow.contains("workflow_call:"));
    assert!(
        workflow.contains("concurrency:\n  group: rustdoctor-pages\n  cancel-in-progress: false")
    );
    assert!(workflow.contains("permissions:\n  contents: read"));

    for path in [
        "\"catalog.toml\"",
        "\"projects/**\"",
        "\"crates/**/units.jsonl\"",
        "\"crates/**/auto.jsonl\"",
        "\"manual/**\"",
    ] {
        assert!(
            workflow.contains(path),
            "deploy paths filter is missing {path}"
        );
    }

    assert!(!workflow.contains("secrets."));
    assert!(!workflow.contains("OPENAI_API_KEY"));
    assert!(!workflow.contains("archive translate"));
    assert!(!workflow.contains("--backend"));
    assert!(!workflow.contains("archive update"));
    assert!(!workflow.contains("archive sync"));
    assert!(!workflow.contains("git commit"));
    assert!(!workflow.contains("git push"));

    let build_site = job_block(&workflow, "build-site");
    let deploy = job_block(&workflow, "deploy");
    assert!(build_site.contains("actions/configure-pages@v5"));
    assert!(build_site.contains("actions/upload-pages-artifact@v4"));
    assert!(build_site.contains("archive site build"));
    assert!(build_site.contains("check-html"));
    assert!(build_site.contains("--base-path"));
    assert!(build_site.contains("archive/target/site-cache"));
    assert!(build_site.contains("projects/*/manifest.json"));
    assert!(!build_site.contains("contents: write"));
    assert!(!build_site.contains("pages: write"));

    assert!(deploy.contains("needs: build-site"));
    assert!(deploy.contains("environment:\n      name: github-pages"));
    assert!(deploy.contains("url: ${{ steps.deployment.outputs.page_url }}"));
    assert!(deploy.contains("pages: write"));
    assert!(deploy.contains("id-token: write"));
    assert!(deploy.contains("actions/deploy-pages@v4"));
    assert!(!deploy.contains("contents: write"));

    assert!(workflow.contains("RUST_TOOLCHAIN: nightly-2026-11-20"));
    assert!(workflow.contains("RUSTDOCTOR_PATCHED_RUSTDOC"));
}

#[test]
fn archive_gitignore_excludes_generated_outputs_but_keeps_archive_data() {
    let ignore = read_template(".gitignore");
    for expected in [
        "/target/",
        "/site/",
        "/projects/*/translations.map.json",
        ".translate-journal.jsonl",
    ] {
        assert!(ignore.contains(expected), ".gitignore missing {expected}");
    }
    for line in ignore.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for kept in [
            "catalog.toml",
            "manual/",
            "units.jsonl",
            "auto.jsonl",
            "manifest.json",
            "Cargo.lock",
        ] {
            assert!(
                !trimmed.contains(kept),
                "archive data path {kept} must not be ignored ({trimmed})"
            );
        }
    }
}
