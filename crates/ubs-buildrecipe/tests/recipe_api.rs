//! Public recipe dispatch and parser behavior beyond upstream parity.

use std::time::{Duration, Instant};

use ubs_buildrecipe::{
    prjconf::{BuildConfig, read_config},
    recipe::{
        RecipeContext, RecipeError, RecipeInfo, RecipeParser, RecipeUsage, apk, arch, deb,
        parse_typed,
    },
};
use ubs_model::types::RecipeType;

type Parse = fn(&BuildConfig, &[u8]) -> Result<RecipeInfo, RecipeError>;
type MeasuredParse = fn(&BuildConfig, &[u8]) -> (Result<RecipeInfo, RecipeError>, RecipeUsage);

fn within_release_budget<T>(case: &str, parse: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = parse();
    if !cfg!(debug_assertions) {
        let elapsed = start.elapsed();
        eprintln!("{case}: {elapsed:?}");
        assert!(
            elapsed <= Duration::from_secs(2),
            "{case}: took {elapsed:?}"
        );
    }
    result
}

fn resource_limit_usage(
    case: &str,
    parse: MeasuredParse,
    config: &BuildConfig,
    input: &[u8],
) -> RecipeUsage {
    let (result, usage) = within_release_budget(case, || parse(config, input));
    assert_eq!(result, Err(RecipeError::ResourceLimit), "{case}");
    assert_eq!(usage.input_bytes, input.len(), "{case}");
    usage
}

macro_rules! golden_recipe {
    ($path:literal) => {
        include_bytes!(concat!("../../../testdata/recipe/golden/recipe/", $path))
    };
}

#[test]
fn production_dispatch_matches_module_parsers() {
    let config = read_config(b"x86_64", b"");
    let ctx = RecipeContext::default();
    let cases: [(RecipeType, Parse, &[u8]); 5] = [
        (
            RecipeType::Arch,
            arch::parse,
            golden_recipe!("pkgbuild-basic/PKGBUILD"),
        ),
        (
            RecipeType::Arch,
            arch::parse,
            golden_recipe!("pkgbuild-split/PKGBUILD"),
        ),
        (
            RecipeType::Dsc,
            deb::parse,
            golden_recipe!("dsc-basic/demo.dsc"),
        ),
        (
            RecipeType::Dsc,
            deb::parse,
            golden_recipe!("control-basic/debian/control"),
        ),
        (
            RecipeType::Apk,
            apk::parse,
            golden_recipe!("apkbuild-basic/APKBUILD"),
        ),
    ];
    for (ty, parse, input) in cases {
        let expected = parse(&config, input).expect("golden recipe parses");
        let parser = RecipeParser::new(ty, &config).expect("enabled parser");
        assert_eq!(parser.parse(input, &ctx).as_ref(), Ok(&expected));
        assert_eq!(parse_typed(ty, &config, input, &ctx), Ok(expected));
    }
}

#[test]
fn production_apkbuild_parses_helm_case_comments() {
    let input = include_bytes!("../../../testdata/recipe/limits/recipe/apk-case-comment/APKBUILD");
    let ctx = RecipeContext::default();
    let digest = "sha512:099feb87d6270cc003f35010d567d8fc46054899824c788c962b7be15e1fa094cd\
                  01b07d05704e45b87217ecd8681f5548cb79298177620b2cd49569ed65d719";

    for arch in [
        "x86_64",
        "aarch64",
        "armv7",
        "armhf",
        "riscv64",
        "loongarch64",
    ] {
        let config = read_config(arch.as_bytes(), b"");
        let info = parse_typed(RecipeType::Apk, &config, input, &ctx)
            .unwrap_or_else(|err| panic!("helm APKBUILD on {arch}: {err:?}"));

        assert_eq!(info.name, Some("helm".into()), "{arch}");
        assert_eq!(info.version, Some("3.18.0".into()), "{arch}");
        assert_eq!(info.release, Some("r0".into()), "{arch}");
        assert_eq!(info.deps, ["bash", "go"], "{arch}");
        assert_eq!(
            info.subpacks,
            [
                "helm",
                "helm-bash-completion",
                "helm-fish-completion",
                "helm-zsh-completion",
            ],
            "{arch}"
        );
        let [asset] = info.remote_assets.as_slice() else {
            panic!(
                "expected one remote asset on {arch}: {:?}",
                info.remote_assets
            );
        };
        assert_eq!(
            asset.url,
            Some("https://github.com/helm/helm/archive/v3.18.0.tar.gz".into()),
            "{arch}"
        );
        assert_eq!(asset.file, Some("helm-3.18.0.tar.gz".into()), "{arch}");
        assert_eq!(asset.digest, Some(digest.into()), "{arch}");
    }
}

#[test]
fn production_apkbuild_case_comments_preserve_arch_checkdepends() {
    let ctx = RecipeContext::default();
    for (pending_comment, matched_comment) in [
        ("  # x86_64) bogus", ""),
        ("  # got []x(nil)", ""),
        ("", "    # not an arm terminator ;;"),
    ] {
        let input = format!(
            r#"pkgname=example
depends=runtime
checkdepends=check-tool
case "$CARCH" in
{pending_comment}
  x86_64)
{matched_comment}
    options="!check"
    ;;
esac
"#
        );
        for (arch, expected_deps) in [
            ("x86_64", &["runtime"][..]),
            ("aarch64", &["runtime", "check-tool"][..]),
        ] {
            let config = read_config(arch.as_bytes(), b"");
            let info = parse_typed(RecipeType::Apk, &config, input.as_bytes(), &ctx)
                .unwrap_or_else(|err| panic!("{arch}: {err:?}\n{input}"));
            assert_eq!(info.deps.as_slice(), expected_deps, "{arch}:\n{input}");
        }
    }
}

#[test]
fn production_apkbuild_rejects_malformed_case_glob_after_comment() {
    let ctx = RecipeContext::default();
    let input = br#"pkgname=example
case "$CARCH" in
  # A comment before the actual pattern.
  x86_64|[z-a]) options="!check" ;;
esac
"#;
    for arch in ["x86_64", "aarch64"] {
        let config = read_config(arch.as_bytes(), b"");
        let result = parse_typed(RecipeType::Apk, &config, input, &ctx);
        assert!(
            matches!(result, Err(RecipeError::Malformed(_))),
            "{arch}: {result:?}"
        );
    }
}

#[test]
fn production_spec_dispatch_uses_backend_conflicts_and_package_context() {
    let config = read_config(b"x86_64", b"Type: spec\n");
    let ctx = RecipeContext {
        obs_package: Some(b"demo"),
        ..RecipeContext::default()
    };
    let input = b"Name: @OBS_PACKAGE@\nBuildRequires: compiler\nBuildConflicts: old-tool\n";
    let parser = RecipeParser::new(RecipeType::Spec, &config).expect("enabled spec parser");
    let info = parser.parse(input, &ctx).expect("valid spec");
    assert_eq!(info.name, Some("demo".into()));
    assert_eq!(info.deps, ["compiler", "!old-tool"]);
    assert_eq!(
        parse_typed(RecipeType::Spec, &config, input, &ctx),
        Ok(info)
    );
}

#[test]
fn unverified_types_remain_unsupported() {
    let config = read_config(b"x86_64", b"");
    for ty in [
        RecipeType::Kiwi,
        RecipeType::ProductCompose,
        RecipeType::LiveBuild,
        RecipeType::Collax,
        RecipeType::Snapcraft,
        RecipeType::Appimage,
        RecipeType::Docker,
        RecipeType::Fissile,
        RecipeType::PreinstallImage,
        RecipeType::SimpleImage,
        RecipeType::Helm,
        RecipeType::Flatpak,
        RecipeType::Mkosi,
    ] {
        assert!(!ty.is_enabled(), "{ty:?}");
        assert!(
            matches!(
                RecipeParser::new(ty, &config),
                Err(RecipeError::Unsupported(rejected)) if rejected == ty
            ),
            "{ty:?}"
        );
    }
}

#[test]
fn measured_parsing_preserves_successful_results() {
    let config = read_config(b"x86_64", b"");
    let cases: [(Parse, MeasuredParse, &[u8]); 3] = [
        (
            deb::parse,
            deb::parse_measured,
            golden_recipe!("dsc-basic/demo.dsc"),
        ),
        (
            arch::parse,
            arch::parse_measured,
            golden_recipe!("pkgbuild-basic/PKGBUILD"),
        ),
        (
            apk::parse,
            apk::parse_measured,
            golden_recipe!("apkbuild-basic/APKBUILD"),
        ),
    ];
    for (parse, measure, input) in cases {
        let (result, usage) = measure(&config, input);
        let expected = parse(&config, input).expect("golden recipe parses");
        assert_eq!(result, Ok(expected));
        assert_eq!(usage.input_bytes, input.len());
    }
}

#[test]
fn recipe_input_size_is_inclusive() {
    const MAX_INPUT_BYTES: usize = 4 << 20;

    let config = read_config(b"x86_64", b"");
    let mut input = b"Source: big\n\n".to_vec();
    input.resize(MAX_INPUT_BYTES + 1, b'#');
    let parsers: [(&str, Parse, MeasuredParse); 3] = [
        ("dsc input size", deb::parse, deb::parse_measured),
        ("PKGBUILD input size", arch::parse, arch::parse_measured),
        ("APKBUILD input size", apk::parse, apk::parse_measured),
    ];
    for (case, parse, measure) in parsers {
        let (result, usage) =
            within_release_budget(case, || measure(&config, &input[..MAX_INPUT_BYTES]));
        assert!(result.is_ok(), "{case}: {result:?}");
        assert_eq!(usage.input_bytes, MAX_INPUT_BYTES, "{case}");

        let (result, usage) = measure(&config, &input);
        assert_eq!(result, parse(&config, &input), "{case}");
        assert_eq!(result, Err(RecipeError::ResourceLimit), "{case}");
        let mut expected = RecipeUsage::default();
        expected.input_bytes = input.len();
        assert_eq!(
            usage, expected,
            "{case}: oversize input never entered evaluation"
        );
    }
}

#[test]
fn exponential_expansion_is_bounded() {
    let config = read_config(b"x86_64", b"");
    let apkbuild = b"x=ab\nwhile [ 1 -eq 1 ]; do\nx=\"$x$x\"\ndone\n";
    resource_limit_usage(
        "APKBUILD exponential expansion",
        apk::parse_measured,
        &config,
        apkbuild,
    );
    let mut pkgbuild = b"x=(aaaaaaaaaaaaaaaa)\n".to_vec();
    for _ in 0..40 {
        pkgbuild.extend_from_slice(b"x+=($x)\n");
    }
    resource_limit_usage(
        "PKGBUILD exponential expansion",
        arch::parse_measured,
        &config,
        &pkgbuild,
    );
}

#[test]
fn expansion_limit_errors_retain_consumed_bytes_and_peak_depth() {
    const EXPANSION_LIMIT: usize = 32 << 20;

    let config = read_config(b"x86_64", b"");
    let usage = resource_limit_usage(
        "PKGBUILD expansion bytes",
        arch::parse_measured,
        &config,
        include_bytes!("../../../testdata/recipe/limits/recipe/pkgbuild-expansion-bytes/PKGBUILD"),
    );
    assert!(
        (EXPANSION_LIMIT - 65_536 + 1..=EXPANSION_LIMIT).contains(&usage.expansion_bytes),
        "{usage:?}"
    );

    let usage = resource_limit_usage(
        "APKBUILD replayed condition capture work",
        apk::parse_measured,
        &config,
        include_bytes!("../../../testdata/recipe/limits/recipe/apk-capture-work/APKBUILD"),
    );
    assert!(
        (EXPANSION_LIMIT - (1 << 20)..=EXPANSION_LIMIT).contains(&usage.expansion_bytes),
        "{usage:?}"
    );

    let usage = resource_limit_usage(
        "APKBUILD expansion depth",
        apk::parse_measured,
        &config,
        include_bytes!("../../../testdata/recipe/limits/recipe/apk-expansion-depth/APKBUILD"),
    );
    assert_eq!(usage.max_depth, 64);
}

#[test]
fn unterminated_quotes_stay_linear() {
    let config = read_config(b"x86_64", b"");
    let mut input = b"pkgname=open\ndepends=\"start\n".to_vec();
    for _ in 0..200_000 {
        input.extend_from_slice(b"more\n");
    }
    let parsed = within_release_budget("APKBUILD unterminated quote", || {
        apk::parse(&config, &input)
    })
    .expect("an open quote consumes the file");
    assert_eq!(parsed.name, Some("open".into()));
    assert!(parsed.deps.is_empty());
}

#[test]
fn apkbuild_counts_line_visits_at_the_limit_and_in_replayed_loops() {
    const MAX_LINE_VISITS: usize = 256 * 1024;

    let config = read_config(b"x86_64", b"");
    let lines = vec![b'\n'; MAX_LINE_VISITS + 1];
    let (result, usage) = within_release_budget("APKBUILD line visits", || {
        apk::parse_measured(&config, &lines[..MAX_LINE_VISITS])
    });
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(usage.line_visits, MAX_LINE_VISITS);
    let usage = resource_limit_usage(
        "APKBUILD exhausted line visits",
        apk::parse_measured,
        &config,
        &lines,
    );
    assert_eq!(usage.line_visits, MAX_LINE_VISITS);

    let input = include_bytes!("../../../testdata/recipe/limits/recipe/apk-line-visits/APKBUILD");
    let usage = resource_limit_usage(
        "APKBUILD loop line visits",
        apk::parse_measured,
        &config,
        input,
    );
    // A replay is rejected before any of its lines are charged if the whole body will not fit.
    let source_lines = input.split(|&byte| byte == b'\n').count();
    assert!(
        (MAX_LINE_VISITS - source_lines..MAX_LINE_VISITS).contains(&usage.line_visits),
        "{usage:?}"
    );
}

#[test]
fn apkbuild_counts_glob_compilations_at_the_limit() {
    let config = read_config(b"x86_64", b"");
    let usage = resource_limit_usage(
        "APKBUILD glob compilations",
        apk::parse_measured,
        &config,
        include_bytes!("../../../testdata/recipe/limits/recipe/apk-glob-compilations/APKBUILD"),
    );
    assert_eq!(usage.glob_compilations, 512);
}

#[test]
fn upstream_failures_are_reported_as_malformed() {
    let config = read_config(b"x86_64", b"");
    let cases: [(Parse, MeasuredParse, &[u8]); 2] = [
        (
            arch::parse,
            arch::parse_measured,
            b"pkgname='example'\nelif [ -n x ]; then\n",
        ),
        (
            apk::parse,
            apk::parse_measured,
            b"pkgname='example'\ncase \"$CARCH\" in\n[z-a]) x=1 ;;\nesac\n",
        ),
    ];
    for (parse, measure, input) in cases {
        let (result, usage) = measure(&config, input);
        assert_eq!(result, parse(&config, input));
        assert!(
            matches!(result, Err(RecipeError::Malformed(_))),
            "{result:?}"
        );
        assert_eq!(usage.input_bytes, input.len());
        assert!(usage.expansion_bytes >= b"example".len(), "{usage:?}");
    }
}

#[test]
fn parsing_is_deterministic_across_threads() {
    let config = read_config(b"x86_64", b"");
    let recipe = golden_recipe!("apkbuild-basic/APKBUILD");
    let expected = apk::parse(&config, recipe).expect("parses");
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| apk::parse(&config, recipe)))
            .collect();
        for handle in handles {
            assert_eq!(handle.join().expect("no panic").as_ref(), Ok(&expected));
        }
    });
}
