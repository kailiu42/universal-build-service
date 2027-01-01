# Build a project `kernel-ubs` package

Each directory is an independent RFC-0010 source recipe. Build it in an
x86_64 container or chroot against the project's distribution repositories.
Debian calls the binary architecture `amd64`. Install build dependencies
from the same repositories into the isolated build root **before** building.
The recipes do not download a kernel, use the build host's kernel release,
or put the UBS agent into the initrd.

## Bootstrap in UBS

1. Create a separate bootstrap project with a repository (for example,
   `bootstrap`) for `x86_64`. Add the matching distribution binary repositories
   as repository paths. For RPM use the full distribution configuration from a
   VM-free base, not just the format selector in `rpm/bootstrap.prjconf`.
   Neither the base nor its inherited paths may select `kernel-ubs` or the
   stock OBS `kernel-obs-build` in `VMinstall`. In particular, don't use a
   Leap/SLFO consumer configuration unmodified as this base.
2. Set the project's `worker_pool` to an approved independent container
   pool and its isolation policy to `any`. `any` does not pick a pool or
   authorize a worker. The pool needs a certified compatible worker
   registered under a distinct ID using worker-role OIDC credentials.
   Do this only for the bootstrap project,
   not for consumers. Save the format's `bootstrap.prjconf`
   as `_config` (merge it with the distribution configuration if needed).
   Inspect `osc buildconfig PROJECT bootstrap` before triggering builds: the
   effective `VMinstall` must not select this package, directly or through
   dependency expansion. The same requirement applies to repositories
   building the kernel and initrd generation tools.
3. Create the source package `kernel-ubs` in the bootstrap project, then
   check it out with `osc checkout PROJECT kernel-ubs`. Copy the source
   files below into that working copy, then `osc add FILE...` and
   `osc commit -m 'Import RFC-0010 kernel-ubs recipe'`. Do not upload
   `*.prjconf` as package sources or upload previously built binaries.

   | Format | Files to import |
   | --- | --- |
   | RPM | `kernel-ubs.spec`, `build-images.sh` and `dracut.conf` |
   | Debian | The `.dsc` from `dpkg-buildpackage -us -uc -S` in the `debian/` recipe directory, plus **every** attachment in the `.dsc`; do not upload only the `debian/` packaging tree |
   | Arch | `PKGBUILD` and all its local `source` files |
   | Alpine | `APKBUILD` and all its local `source` files |

4. After the bootstrap build publishes a complete and verified binary, add
   `<path project="PROJECT" repository="bootstrap"/>` to the consumer
   repository in `_meta` and add the corresponding `consumer.prjconf`
   directive to the consumer's `_config`. Inspect the effective build config
   and buildinfo: the **actual** `kernel-ubs` binary must be the one from
   the bootstrap repository, in `VMinstall`. Remove inherited selections
   of the stock OBS package before switching workers; it is not a fallback.
   Do not add `VMinstall` to the bootstrap project or mark actual kernel
   dependencies `notmeta`.

The bootstrap build does not enable any worker capabilities. Use only formats
supported by the deployed worker when configuring native KVM consumers.
Before upgrading RPM consumers to this boot contract, publish a verified
replacement that contains both early tools on the consumer's build path.

## Native build and inspection

Use a clean build root with only the selected target kernel installed. Run the
packaging commands as a regular build user, with a private work tree. Run any
dependency installation and package-manager triggers when provisioning that
build root. The target image and its matching module tree must be readable by
the build user.

For example, use a Leap 16.0, Debian, Arch Linux or Alpine x86_64 container
or chroot for the corresponding recipe. After building, set `$artifact` to
the absolute path of the resulting **binary** package and create an empty
inspection directory with `work=$(mktemp -d)`. In each case, review the
archive listing against the checks below before extracting.

- **RPM:** copy the files declared by `Source` to the RPM build tree's
  `SOURCES` directory, then run `rpmbuild -ba kernel-ubs.spec`. Inspect with
  `rpmlint "$artifact"` and run:

  ```sh
  test "$(rpm -qp --qf '%{NAME} %{ARCH}' "$artifact")" = 'kernel-ubs x86_64'
  rpm2cpio "$artifact" | cpio -itv
  ```

  After reviewing the listing:

  ```sh
  rpm2cpio "$artifact" | (cd "$work" && cpio -id --no-absolute-filenames --no-preserve-owner)
  lsinitrd "$work/.build.initrd.kvm"
  ```

- **Debian:** run `dpkg-buildpackage -us -uc -S` from the recipe directory.
  Check the resulting source header with `grep -Fx 'Source: kernel-ubs' "$dsc"`.
  Unpack it with `dpkg-source -x "$dsc" clean-tree`, then run
  `dpkg-buildpackage -us -uc -b` in `clean-tree`. Inspect with
  `lintian "$changes"` and run:

  ```sh
  test "$(dpkg-deb -f "$artifact" Package)" = kernel-ubs
  test "$(dpkg-deb -f "$artifact" Architecture)" = amd64
  dpkg-deb -c "$artifact"
  ```

  After reviewing the listing:

  ```sh
  dpkg-deb -x "$artifact" "$work"
  lsinitramfs "$work/.build.initrd.kvm"
  ```

- **Arch:** run `makepkg --cleanbuild` and `namcap PKGBUILD "$artifact"`.
  Makepkg 7.1 rejects root dotfiles by default. The recipe allows only the
  two required boot files in that check; unrelated dotfiles and other
  makepkg checks still fail as usual. Namcap's no-ELF warning for the outer
  package is left visible (the kernel is a bzImage).

  ```sh
  bsdtar -xOf "$artifact" .PKGINFO | grep -Fx 'pkgname = kernel-ubs'
  bsdtar -xOf "$artifact" .PKGINFO | grep -Fx 'arch = x86_64'
  bsdtar -tvf "$artifact"
  ```

  After reviewing the listing:

  ```sh
  bsdtar -xf "$artifact" -C "$work"
  lsinitcpio -a "$work/.build.initrd.kvm"
  ```

- **Alpine:** provision an `abuild` signing key in the isolated build root
  (`abuild-keygen -a`, then trust its public key in that root). Run
  `abuild validate` and `abuild -d`; `linux-firmware-none` satisfies the
  kernel's firmware dependency for the virtual devices used here. GNU tar
  reads all APK v2 streams; `apk add` and `apk manifest` do not expose the
  root dotfiles, which the worker reads directly from the archive.

  ```sh
  apk verify "$artifact"
  tar --ignore-zeros -xOzf "$artifact" .PKGINFO | grep -Fx 'pkgname = kernel-ubs'
  tar --ignore-zeros -xOzf "$artifact" .PKGINFO | grep -Fx 'arch = x86_64'
  tar --ignore-zeros -tvzf "$artifact"
  ```

  After reviewing the listing:

  ```sh
  tar --ignore-zeros -xzf "$artifact" -C "$work"
  gzip -dc "$work/.build.initrd.kvm" | cpio -itv
  ```

For every format, inspect and hash the extracted pair:

```sh
kernel="$work/.build.kernel.kvm"
initrd="$work/.build.initrd.kvm"
for image in "$kernel" "$initrd"; do
    test -f "$image" && test ! -L "$image" && test -s "$image" || exit 1
done
test "$(wc -c < "$kernel")" -le 134217728 || exit 1
test "$(wc -c < "$initrd")" -le 536870912 || exit 1
file "$kernel" "$initrd"
sha256sum "$artifact" "$kernel" "$initrd"
```

For every sample, record the source revision, effective project config,
distribution repository baseline, resolved kernel package version, kernel
release and SHA-256 of the package, kernel and initrd. Check all of the following
before selecting the package for a consumer:

- The native package header (or `.PKGINFO`) names `kernel-ubs` and
  identifies the target architecture, not `all`, `any` or `noarch`.
- Count members in the package listing **before** extracting: exactly one
  regular `./.build.kernel.kvm` and `./.build.initrd.kvm` at the package root
  (the leading `./` is optional). They are nonempty, not links, and no larger
  than 128 MiB and 512 MiB respectively. Debian/Arch lint exceptions are
  limited to diagnostics for these two root entries.
- The kernel is an x86 bzImage with the selected release. Check its
  configuration for devtmpfs, proc, sysfs, and serial console support.
  Check `virtio_pci`, `virtio_blk`, `vmw_vsock_virtio_transport` and `ext4`
  against that release's `modules.builtin` or the packaged module files,
  transitive dependencies and module indexes. There must be no other release
  in the initrd.
- Inspect the loader, symlink targets and libraries of `modprobe` and
  `mkfs.ext4`. They must already be available when `rdinit=/ubs/runner`
  bypasses `/init`. Leave the entire `/ubs` namespace to the agent overlay.
  Do not run tools from an untrusted downloaded archive on the host.

Keep RPM, Debian, Arch and Alpine staging publish and VM consumer results
separate from native package build results. Only the staging VM build checks
guest driver registration, the vsock handshake and the running kernel release.

## RPM source selection

Staging builds the local RPM recipe in `UBS:Bootstrap/standard/x86_64`
against the VM-free SLFO lock, not a stock `kernel-obs-build` imported
from SLFO or Backports. The seed uses `UBS_SEED_RECIPE_DIR`, defaulting
to `../../worker/kernel-ubs/rpm` relative to `seed.sh`. Only the
three recipe sources are uploaded. The bootstrap project uses `any`
and its own container pool; the Leap consumer puts the bootstrap path
first and uses `kvm` and `staging-primary`. `home:admin` inherits the
Leap build path. See the [Staging operator and acceptance procedure](../../staging/README.md#verify-and-maintain-the-staging-examples)
for worker authorization, browser policy updates, and the checks that
match the published RPM and raw boot payload digests to the resolved
inputs and logs of all five Leap builds. The separate
[stock Leap sample](../leap-16-stock-initrd.md) lacks `mkfs.ext4`
and does not provide evidence of the required vsock driver.

`rpmlint` can report `no-binary` and root-path/FHS diagnostics for these boot
images. Publish a freshly verified package in your RPM bootstrap repository
and verify its object digest on the consuming path before upgrading the
worker: the worker does not add missing tools to the initrd.
