# OBS source oracle

Build from the repository root using the pinned upstream code:

```sh
docker build -t ubs-source-oracle -f crates/ubs-source/oracle/Containerfile \
  --build-arg OBS_COMMIT=d0db5019b21101973cd2024a11ad0dc3c11525c8 \
  --build-arg OBS_BUILD_TAG=20261204 \
  --build-arg OBS_BUILD_COMMIT=a1d70618b41ab5bc2f31985ae20d9af106060745 \
  crates/ubs-source/oracle
```

## Link expansion

Place the complete flat source trees in `link/` (including `_link` and any
patches) and `target/`. Place this `input.json` beside them:

```json
{
  "link": {"project":"Example:Link","package":"example","rev":"2","vrev":"2"},
  "target": {"project":"Example:Target","package":"example","rev":"3","vrev":"1"}
}
```

If the link is a branch with a different base tree, also stage it in `base/`
and provide its `base` metadata with the target's project and package. Tree
hashes are computed from the supplied bytes and any recorded service marker.
If a raw OBS directory has `<serviceinfo xsrcmd5="…">`, set `service_xsrcmd5`
on that revision to include the hidden `/SERVICE` entry in its digest. The
command expands one link to a locally staged target.
It does not fetch remote links or unpack delta-backed `.obscpio` inputs.

```sh
docker run --rm --network none -v "$fixture:/fixtures:ro" \
  --entrypoint /usr/bin/perl ubs-source-oracle -I/obs-build -I/obs/src/backend \
  /oracle/expand.pl /obs/src/backend /fixtures
```

The result is JSON containing the target `srcmd5`, unexpanded link `lsrcmd5`,
expanded link `xsrcmd5` and `vrev`, and the `files` map of expanded file names
to MD5 digests. To also save the exact expanded files, mount a writable
directory and pass a new subdirectory in that mount as the final argument.
The default container user is UID 65534.
