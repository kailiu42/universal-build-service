use std::{
    collections::HashSet,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use aws_lc_rs::digest::{SHA256, digest};
use ubs_db::{
    build::jobs::PgBuildJobQueue,
    sign::{PesignBinding, PgPesignBindings, PgSignTaskQueue},
    testing::TestDb,
};
use ubs_signer::Signer;
use ubs_storage_client::sign::SignPesignDigestsRequest;
use x509_parser::pem::parse_x509_pem;

use super::{
    PESIGN_POLICY, PROJECT, claim_pesign_build, claim_pesign_task, commit_pesign_build, create,
    pesign_originals, pesign_request, schedule_pesign_build, seed_projects, settings_with_extra,
    sign_pesign, stored_key,
};

#[path = "../../../../testdata/binary-corpus/corpus.rs"]
mod corpus;

const MODULE_SIGNATURE_MAGIC: &[u8] = b"~Module signature appended~\n";
const PROJECT_CERT: &str = "project.pem";
const PUBLIC_KEY: &str = "project.pub";
const ATTRIBUTES: &str = "signed-attributes.der";
const UNSIGNED_EFI: &str = "unsigned.efi";
const SIGNED_EFI: &str = "signed.efi";
const MODULE: &str = "module.ko";
const SIGNATURE: &str = "signature.bin";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Shim,
    XzModule,
    ZstdModule,
}

struct Input {
    dir: PathBuf,
    kind: Kind,
}

#[tokio::test]
#[ignore = "requires the binary corpus and native RPM, PE, NSS and OpenSSL tools"]
async fn corpus_pesign_signatures_verify_on_real_efi_and_modules() {
    let samples = corpus::samples().expect("read and validate binary corpus");
    let cases: Vec<_> = samples
        .iter()
        .filter_map(|sample| {
            let kind = match sample.format.as_str() {
                "rpm" if sample.name == "shim" => Kind::Shim,
                "module" => match sample.path.extension().and_then(|ext| ext.to_str()) {
                    Some("xz") => Kind::XzModule,
                    Some("zst") => Kind::ZstdModule,
                    _ => panic!("unsupported module compression: {}", sample.path.display()),
                },
                _ => return None,
            };
            Some((sample, kind))
        })
        .collect();
    let shims: HashSet<_> = cases
        .iter()
        .filter(|(_, kind)| *kind == Kind::Shim)
        .map(|(sample, _)| &sample.distro)
        .collect();
    assert!(shims.len() >= 2, "need shim RPMs from both distributions");
    for kind in [Kind::XzModule, Kind::ZstdModule] {
        assert!(
            cases.iter().any(|(_, found)| *found == kind),
            "need both xz and zstd kernel modules"
        );
    }

    let test = TestDb::start().await;
    let db = test.db();
    let scratch = tempfile::tempdir().expect("isolated signer and NSS database");
    let dir = scratch
        .path()
        .canonicalize()
        .expect("absolute scratch path");
    let settings = settings_with_extra(&dir, "corpus", &[1; 32], PESIGN_POLICY);
    let signer = Signer::from_settings(db.clone(), &settings.signer).expect("load corpus signer");
    seed_projects(db).await;
    let created = create(&signer, PROJECT, None).await;
    let key = stored_key(db, created.key_id).await;
    let certificate = key.ssl_certificate.as_deref().expect("project X.509");
    let (_, pem) = parse_x509_pem(certificate.as_bytes()).expect("parse project X.509");
    let binding = PesignBinding {
        key_id: key.id,
        fingerprint: key.fingerprint,
        cert_der_sha256: digest(&SHA256, &pem.contents)
            .as_ref()
            .try_into()
            .expect("SHA-256 certificate digest"),
    };
    fs::write(dir.join(PROJECT_CERT), certificate).expect("write project certificate");
    checked(native(&dir, "openssl").args([
        "x509",
        "-pubkey",
        "-noout",
        "-in",
        PROJECT_CERT,
        "-out",
        PUBLIC_KEY,
    ]));
    fs::create_dir(dir.join("nss")).expect("create isolated NSS database directory");
    checked(native(&dir, "certutil").args(["-N", "-d", "sql:nss", "--empty-password"]));
    checked(native(&dir, "certutil").args([
        "-A",
        "-d",
        "sql:nss",
        "-n",
        "project",
        "-t",
        ",,",
        "-a",
        "-i",
        PROJECT_CERT,
    ]));

    let mut inputs = Vec::with_capacity(cases.len());
    let mut sha256 = Vec::with_capacity(cases.len());
    for (index, (sample, kind)) in cases.iter().enumerate() {
        let case = dir.join(format!("{index}-{}", sample.name));
        fs::create_dir(&case).expect("create isolated input directory");
        let input = Input {
            dir: case,
            kind: *kind,
        };
        input.prepare(sample);
        let hash = checked(native(&input.dir, "openssl").args([
            "dgst",
            "-sha256",
            "-binary",
            input.signing_payload(),
        ]))
        .stdout;
        assert_eq!(hash.len(), 32, "hash {}", sample.path.display());
        sha256.push(hash);
        inputs.push(input);
    }

    // Prepare native inputs before claiming a lease; only their prehashes reach the signer.
    let shard = schedule_pesign_build(db).await;
    let builds = PgBuildJobQueue::new(db).with_pesign_followups();
    let lease = claim_pesign_build(&builds).await;
    PgPesignBindings::new(db)
        .bind(lease, &binding)
        .await
        .expect("bind the project key to the first build");
    commit_pesign_build(db, lease, &pesign_originals()).await;
    let claim = claim_pesign_task(&PgSignTaskQueue::new(db), shard).await;
    let request = SignPesignDigestsRequest {
        sha256,
        ..pesign_request(&claim, &binding)
    };
    let signatures = sign_pesign(&signer, request)
        .await
        .expect("sign real PE and module prehashes");
    assert_eq!(signatures.len(), inputs.len());
    for (input, signature) in inputs.iter().zip(signatures) {
        input.verify(&signature);
    }
    test.close().await;
}

impl Input {
    fn prepare(&self, sample: &corpus::Sample) {
        match self.kind {
            Kind::Shim => self.prepare_shim(sample),
            Kind::XzModule | Kind::ZstdModule => {
                let tool = if self.kind == Kind::XzModule {
                    "xz"
                } else {
                    "zstd"
                };
                let module = checked(
                    native(&self.dir, tool)
                        .args(["-dc", "--"])
                        .arg(&sample.path),
                )
                .stdout;
                let unsigned = unsigned_module(&module);
                fs::write(self.dir.join(MODULE), unsigned).expect("write unsigned kernel module");
            }
        }
    }

    fn prepare_shim(&self, sample: &corpus::Sample) {
        let member = match sample.distro.as_str() {
            "openeuler" => "./boot/efi/EFI/openEuler/shimx64.efi",
            // Leap's shim.efi is a symlink; extract its regular target.
            "opensuse" => "./usr/share/efi/x86_64/shim-sles.efi",
            distro => panic!("no shim member specified for {distro}"),
        };
        let rpm = File::open(&sample.path).expect("open shim RPM");
        let archive = File::create(self.dir.join("shim.tar")).expect("create RPM payload tar");
        // Ubuntu's rpm2cpio exits unsuccessfully on the openEuler XZ payload.
        checked(
            native(&self.dir, "rpm2archive")
                .args(["-n", "-"])
                .stdin(rpm)
                .stdout(archive),
        );
        let image = File::create(self.dir.join(UNSIGNED_EFI)).expect("create extracted EFI file");
        checked(
            native(&self.dir, "tar")
                .args(["-xOf", "shim.tar", "--", member])
                .stdout(image),
        );

        let count = self.shim_signature_count();
        assert!(
            count > 0,
            "no upstream signatures in {}",
            sample.path.display()
        );
        // Each removal targets the first signature still in the table.
        for _ in 0..count {
            checked(native(&self.dir, "sbattach").args(["--remove", UNSIGNED_EFI]));
        }
        assert_eq!(
            self.shim_signature_count(),
            0,
            "upstream signatures remain in {}",
            sample.path.display()
        );
        // pesign -E exports the DER that is signed, not the Authenticode image hash.
        checked(native(&self.dir, "pesign").args([
            "-d",
            "sha256",
            "-i",
            UNSIGNED_EFI,
            "-E",
            ATTRIBUTES,
        ]));
    }

    fn shim_signature_count(&self) -> usize {
        let signatures = checked(native(&self.dir, "sbverify").args(["--list", UNSIGNED_EFI]));
        String::from_utf8_lossy(&signatures.stdout)
            .lines()
            .filter(|line| line.starts_with("signature "))
            .count()
    }

    fn signing_payload(&self) -> &str {
        match self.kind {
            Kind::Shim => ATTRIBUTES,
            Kind::XzModule | Kind::ZstdModule => MODULE,
        }
    }

    fn verify(&self, signature: &[u8]) {
        fs::write(self.dir.join(SIGNATURE), signature).expect("write raw RSA signature");
        // As in the QA oracle, verify the raw PKCS#1 v1.5 signature over the exact input.
        let verify_raw = || {
            let mut cmd = native(&self.dir, "openssl");
            cmd.args([
                "dgst",
                "-sha256",
                "-sigopt",
                "rsa_padding_mode:pkcs1",
                "-verify",
                "../project.pub",
                "-signature",
                SIGNATURE,
                self.signing_payload(),
            ]);
            cmd
        };
        checked(&mut verify_raw());

        match self.kind {
            Kind::Shim => {
                // The NSS DB holds only the public cert. -R wraps the raw signature
                // with the same attributes from -E; -m instead expects a complete CMS.
                checked(native(&self.dir, "pesign").args([
                    "-n",
                    "sql:../nss",
                    "-c",
                    "project",
                    "-d",
                    "sha256",
                    "-R",
                    SIGNATURE,
                    "-I",
                    ATTRIBUTES,
                    "-i",
                    UNSIGNED_EFI,
                    "-o",
                    SIGNED_EFI,
                ]));
                let verify_image = || {
                    let mut cmd = native(&self.dir, "sbverify");
                    cmd.args(["--cert", "../project.pem", SIGNED_EFI]);
                    cmd
                };
                checked(&mut verify_image());
                let path = self.dir.join(SIGNED_EFI);
                let mut image = fs::read(&path).expect("read signed PE image");
                let text = pe_text_offset(&image);
                image[text] ^= 1;
                fs::write(&path, &image).expect("flip one byte inside the signed code section");
                rejected(&mut verify_image(), "Image fails hash check");
            }
            Kind::XzModule | Kind::ZstdModule => {
                let path = self.dir.join(MODULE);
                let mut module = fs::read(&path).expect("read verified module");
                *module.last_mut().expect("nonempty module") ^= 1;
                fs::write(&path, &module).expect("flip one byte inside the signed module");
                rejected(&mut verify_raw(), "Verification failure");
            }
        }
    }
}

fn unsigned_module(module: &[u8]) -> &[u8] {
    let signed = module
        .strip_suffix(MODULE_SIGNATURE_MAGIC)
        .expect("upstream module signature marker");
    // Linux's 12-byte trailer: eight algorithm/type/reserved bytes,
    // then the PKCS#7 length, big-endian (as in the QA module verifier).
    let (body, footer) = signed.split_at(signed.len().checked_sub(12).expect("module footer"));
    assert_eq!(
        footer[..8],
        [0, 0, 2, 0, 0, 0, 0, 0],
        "module PKCS#7 footer"
    );
    let signature_len = u32::from_be_bytes(footer[8..].try_into().expect("CMS length")) as usize;
    assert!(signature_len > 0);
    let unsigned_len = body
        .len()
        .checked_sub(signature_len)
        .expect("module length");
    let unsigned = &body[..unsigned_len];
    assert!(
        unsigned.starts_with(b"\x7fELF"),
        "expected a kernel ELF module"
    );
    unsigned
}

fn pe_text_offset(image: &[u8]) -> usize {
    let word = |offset| u16::from_le_bytes(image[offset..offset + 2].try_into().expect("PE word"));
    let dword =
        |offset| u32::from_le_bytes(image[offset..offset + 4].try_into().expect("PE dword"));
    let pe = dword(0x3c) as usize;
    assert_eq!(&image[pe..pe + 4], b"PE\0\0");
    let section_count = usize::from(word(pe + 6));
    let section_table = pe + 24 + usize::from(word(pe + 20));
    (0..section_count)
        .find_map(|i| {
            let section = section_table + i * 40;
            (&image[section..section + 8] == b".text\0\0\0" && dword(section + 16) != 0)
                .then(|| dword(section + 20) as usize)
        })
        .filter(|&offset| (section_table..image.len()).contains(&offset))
        .expect("nonempty .text section in verified PE image")
}

fn native(dir: &Path, program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(dir).env("LC_ALL", "C").stdin(Stdio::null());
    cmd
}

fn run(cmd: &mut Command) -> Output {
    cmd.output()
        .unwrap_or_else(|error| panic!("run {cmd:?}: {error}"))
}

fn checked(cmd: &mut Command) -> Output {
    let output = run(cmd);
    assert!(
        output.status.success(),
        "{cmd:?} failed with {}: {}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output
}

fn rejected(cmd: &mut Command, message: &str) {
    let output = run(cmd);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.code() == Some(1) && (stdout.contains(message) || stderr.contains(message)),
        "{cmd:?}: expected a signature verification error, got {}: {stdout}{stderr}",
        output.status,
    );
}
