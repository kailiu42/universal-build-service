/// A package ecosystem supported for repository builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RepositoryFormat {
    /// RPM packages and rpm-md repositories.
    Rpm,
    /// Debian packages and APT repositories.
    Debian,
    /// Arch Linux packages and repositories.
    Arch,
    /// Alpine packages and repositories.
    Apk,
}

impl RepositoryFormat {
    /// The recipe kind built for this repository format.
    #[must_use]
    pub const fn recipe_type(self) -> RecipeType {
        match self {
            Self::Rpm => RecipeType::Spec,
            Self::Debian => RecipeType::Dsc,
            Self::Arch => RecipeType::Arch,
            Self::Apk => RecipeType::Apk,
        }
    }

    /// The `Type` directive value for this format.
    #[must_use]
    pub const fn recipe(self) -> &'static str {
        match self {
            Self::Rpm => "spec",
            Self::Debian => "dsc",
            Self::Arch => "arch",
            Self::Apk => "apk",
        }
    }

    /// The `Binarytype` directive value for this format.
    #[must_use]
    pub const fn binary(self) -> &'static str {
        match self {
            Self::Rpm => "rpm",
            Self::Debian => "deb",
            Self::Arch => "arch",
            Self::Apk => "apk",
        }
    }

    /// The `Repotype` directive value for this format.
    #[must_use]
    pub const fn repository(self) -> &'static str {
        match self {
            Self::Rpm => "rpm-md",
            Self::Debian => "debian",
            Self::Arch => "arch",
            Self::Apk => "apk",
        }
    }

    /// File endings accepted for this format's binary packages.
    #[must_use]
    pub const fn binary_suffixes(self) -> &'static [&'static str] {
        match self {
            Self::Rpm => &[".rpm"],
            Self::Debian => &[".deb"],
            Self::Arch => &[".pkg.tar.gz", ".pkg.tar.xz", ".pkg.tar.zst"],
            Self::Apk => &[".apk"],
        }
    }
}

/// A recipe kind identifiable from its filename, including kinds UBS does not build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecipeType {
    /// RPM spec file.
    Spec,
    /// Debian source descriptor or package control file.
    Dsc,
    /// KIWI image recipe.
    Kiwi,
    /// Product composition recipe.
    ProductCompose,
    /// Debian live-build recipe.
    LiveBuild,
    /// Arch PKGBUILD script.
    Arch,
    /// Alpine APKBUILD script.
    Apk,
    /// Collax build recipe.
    Collax,
    /// Snapcraft package recipe.
    Snapcraft,
    /// AppImage build recipe.
    Appimage,
    /// Docker container recipe.
    Docker,
    /// Fissile image configuration.
    Fissile,
    /// OBS preinstall image recipe.
    PreinstallImage,
    /// OBS simple image recipe.
    SimpleImage,
    /// Helm chart metadata.
    Helm,
    /// Flatpak application manifest.
    Flatpak,
    /// mkosi image configuration.
    Mkosi,
}

impl RecipeType {
    /// Recognizes a slash-delimited recipe path using case-sensitive byte patterns.
    #[must_use]
    pub fn from_recipe_name(path: &[u8]) -> Option<Self> {
        for (suffix, kind) in [
            (b".spec".as_slice(), Self::Spec),
            (b".dsc", Self::Dsc),
            (b".kiwi", Self::Kiwi),
            (b".productcompose", Self::ProductCompose),
            (b".livebuild", Self::LiveBuild),
        ] {
            if path.ends_with(suffix) {
                return Some(kind);
            }
        }

        let mut components = path.rsplit(|&byte| byte == b'/');
        let file = components.next()?;
        let mut name = file;
        if let Some(service_output) = file.strip_prefix(b"_service:") {
            let mut parts = service_output.rsplitn(2, |&byte| byte == b':');
            if let (Some(output), Some(_)) = (parts.next(), parts.next()) {
                name = output;
            }
        }

        let kind = match name {
            b"PKGBUILD" => Self::Arch,
            b"APKBUILD" => Self::Apk,
            b"build.collax" => Self::Collax,
            b"snapcraft.yaml" => Self::Snapcraft,
            b"appimage.yml" => Self::Appimage,
            b"Dockerfile" => Self::Docker,
            b"fissile.yml" => Self::Fissile,
            b"_preinstallimage" => Self::PreinstallImage,
            b"simpleimage" => Self::SimpleImage,
            b"Chart.yaml" => Self::Helm,
            b"debian.control" => Self::Dsc,
            b"control" if components.next() == Some(b"debian") => Self::Dsc,
            _ if name.starts_with(b"Dockerfile.") => Self::Docker,
            _ if name.ends_with(b"flatpak.yaml")
                || name.ends_with(b"flatpak.yml")
                || name.ends_with(b"flatpak.json") =>
            {
                Self::Flatpak
            }
            _ if name
                .strip_suffix(b".conf")
                .is_some_and(|stem| stem == b"mkosi" || stem.starts_with(b"mkosi.")) =>
            {
                Self::Mkosi
            }
            _ => return None,
        };
        Some(kind)
    }

    /// The package repository format for this recipe, if UBS builds it.
    #[must_use]
    pub const fn repository_format(self) -> Option<RepositoryFormat> {
        match self {
            Self::Spec => Some(RepositoryFormat::Rpm),
            Self::Dsc => Some(RepositoryFormat::Debian),
            Self::Arch => Some(RepositoryFormat::Arch),
            Self::Apk => Some(RepositoryFormat::Apk),
            Self::Kiwi
            | Self::ProductCompose
            | Self::LiveBuild
            | Self::Collax
            | Self::Snapcraft
            | Self::Appimage
            | Self::Docker
            | Self::Fissile
            | Self::PreinstallImage
            | Self::SimpleImage
            | Self::Helm
            | Self::Flatpak
            | Self::Mkosi => None,
        }
    }

    /// Whether UBS builds this recipe kind.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        self.repository_format().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{RecipeType, RepositoryFormat};

    #[test]
    fn classifies_recipe_paths() {
        use RecipeType::*;

        for (path, expected) in [
            ("p/_service:gen:p.spec", Some(Spec)),
            ("p.dsc", Some(Dsc)),
            ("p.kiwi", Some(Kiwi)),
            ("p.productcompose", Some(ProductCompose)),
            ("p.livebuild", Some(LiveBuild)),
            ("p/_service:gen:PKGBUILD", Some(Arch)),
            ("_service:gen:part:APKBUILD", Some(Apk)),
            ("_service:PKGBUILD", None),
            ("APKBUILD", Some(Apk)),
            ("build.collax", Some(Collax)),
            ("snapcraft.yaml", Some(Snapcraft)),
            ("appimage.yml", Some(Appimage)),
            ("Dockerfile.", Some(Docker)),
            ("Dockerfile.build", Some(Docker)),
            ("Dockerfile.spec", Some(Spec)),
            ("fissile.yml", Some(Fissile)),
            ("_preinstallimage", Some(PreinstallImage)),
            ("simpleimage", Some(SimpleImage)),
            ("Chart.yaml", Some(Helm)),
            ("p-flatpak.json", Some(Flatpak)),
            ("p-flatpak.yaml", Some(Flatpak)),
            ("p-flatpak.yml", Some(Flatpak)),
            ("debian.control", Some(Dsc)),
            ("debian/control", Some(Dsc)),
            ("p/debian/control", Some(Dsc)),
            ("p/debian/_service:gen:control", Some(Dsc)),
            ("p/debian/subdir/control", None),
            ("mkosi.conf", Some(Mkosi)),
            ("mkosi.debug.conf", Some(Mkosi)),
            ("mkosi..conf", Some(Mkosi)),
            ("Containerfile", None),
            ("control", None),
            ("r/p.SPEC", None),
            ("spec", None),
        ] {
            assert_eq!(
                RecipeType::from_recipe_name(path.as_bytes()),
                expected,
                "{path}"
            );
        }
        assert_eq!(RecipeType::from_recipe_name(b"\xff.spec"), Some(Spec));
    }

    #[test]
    fn repository_formats_define_native_recipe_and_package_metadata() {
        use RepositoryFormat::*;

        for (format, kind, recipe, binary, repository, suffixes) in [
            (
                Rpm,
                RecipeType::Spec,
                "spec",
                "rpm",
                "rpm-md",
                &[".rpm"][..],
            ),
            (
                Debian,
                RecipeType::Dsc,
                "dsc",
                "deb",
                "debian",
                &[".deb"][..],
            ),
            (
                Arch,
                RecipeType::Arch,
                "arch",
                "arch",
                "arch",
                &[".pkg.tar.gz", ".pkg.tar.xz", ".pkg.tar.zst"][..],
            ),
            (Apk, RecipeType::Apk, "apk", "apk", "apk", &[".apk"][..]),
        ] {
            assert_eq!(format.recipe_type(), kind);
            assert_eq!(kind.repository_format(), Some(format));
            assert!(kind.is_enabled());
            assert_eq!(format.recipe(), recipe);
            assert_eq!(format.binary(), binary);
            assert_eq!(format.repository(), repository);
            assert_eq!(format.binary_suffixes(), suffixes);
        }
        assert_eq!(RecipeType::Kiwi.repository_format(), None);
        assert!(!RecipeType::Docker.is_enabled());
    }
}
