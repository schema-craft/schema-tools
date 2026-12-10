use serde_json::{Map, Value};

use crate::{error::Error, schema::Schema};

pub mod semantic;

use semantic::Level;

pub struct Bumper;

pub struct BumperOptions {
    pub original: Schema,
    pub kind: BumpKind,
    /// Variant of the current specification used for comparison instead of the processed one
    /// (e.g. dereferenced). Only the processed schema is modified.
    pub compared: Option<Schema>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BumpKind {
    Xversion,
    Semantic,
    Undefined,
}

impl std::str::FromStr for BumpKind {
    type Err = ();

    fn from_str(input: &str) -> Result<BumpKind, Self::Err> {
        match input {
            "x-version" => Ok(BumpKind::Xversion),
            "semantic" => Ok(BumpKind::Semantic),
            _ => Err(()),
        }
    }
}

impl BumperOptions {
    pub fn with_kind(&mut self, value: BumpKind) -> &mut Self {
        self.kind = value;
        self
    }

    pub fn with_compared(&mut self, value: Option<Schema>) -> &mut Self {
        self.compared = value;
        self
    }

    pub fn process(&self, schema: &mut Schema) -> Result<(), Error> {
        if self.kind == BumpKind::Semantic {
            return self.process_semantic(schema);
        }

        let root = schema
            .get_body_mut()
            .as_object_mut()
            .ok_or(Error::InvalidOpenapiSchemaError)?;

        let original = self
            .original
            .get_body()
            .as_object()
            .ok_or(Error::InvalidOpenapiSchemaError)?;

        match self.kind {
            BumpKind::Xversion => {
                let mut bump = (false, false, false);

                let original_info = extract_info(original)?;
                let recent_info = &extract_info_mut(root)?.clone();

                for (property, _) in original_info.into_iter() {
                    if property.starts_with("x-version-") {
                        let original_subversion = extract_version(original_info, property)?;
                        let recent_subversion = extract_version(recent_info, property)?;

                        log::info!(
                            "x: {}, original: {}, recent: {}, ",
                            property,
                            original_subversion,
                            recent_subversion
                        );

                        bump.0 = if original_subversion.major < recent_subversion.major {
                            true
                        } else {
                            bump.0
                        };
                        bump.1 = if original_subversion.minor < recent_subversion.minor {
                            true
                        } else {
                            bump.1
                        };
                        bump.2 = if original_subversion.patch < recent_subversion.patch {
                            true
                        } else {
                            bump.2
                        };
                    }
                }

                let mut original_version = extract_version(original_info, "version")?;
                if bump.0 {
                    original_version.major += 1;
                    original_version.minor = 0;
                    original_version.patch = 0;
                } else if bump.1 {
                    original_version.minor += 1;
                    original_version.patch = 0;
                } else if bump.2 {
                    original_version.patch += 1
                }

                log::info!("bumping version to: {}", original_version);

                let info = extract_info_mut(root)?;
                info.insert(
                    "version".to_string(),
                    Value::String(original_version.to_string()),
                );

                Ok(())
            }
            _ => Err(Error::NotImplemented),
        }
    }
}

impl BumperOptions {
    fn process_semantic(&self, schema: &mut Schema) -> Result<(), Error> {
        let original = self.original.get_body();
        let current = self.compared.as_ref().unwrap_or(schema).get_body();

        let changes = semantic::diff(original, current)?;
        let Some(level) = changes.iter().map(|c| c.level).max() else {
            log::info!("no changes detected, version left untouched");
            return Ok(());
        };

        for change in &changes {
            log::info!("{}", change);
        }

        let original_version = optional_version(extract_info(
            original
                .as_object()
                .ok_or(Error::InvalidOpenapiSchemaError)?,
        )?)?;

        let root = schema
            .get_body_mut()
            .as_object_mut()
            .ok_or(Error::InvalidOpenapiSchemaError)?;
        let info = extract_info_mut(root)?;
        let current_version = optional_version(info)?;

        let version = next_version(original_version, current_version, level);
        log::info!("bumping version ({}) to: {}", level, version);

        info.insert("version".to_string(), Value::String(version.to_string()));
        info.insert(
            "x-version-changelog".to_string(),
            Value::Array(
                changes
                    .iter()
                    .map(|c| Value::String(c.to_string()))
                    .collect(),
            ),
        );

        Ok(())
    }
}

impl Bumper {
    pub fn options(original: Schema) -> BumperOptions {
        BumperOptions {
            original,
            kind: BumpKind::Xversion,
            compared: None,
        }
    }
}

fn optional_version(info: &Map<String, Value>) -> Result<Option<semver::Version>, Error> {
    match info.get("version") {
        None => Ok(None),
        Some(Value::String(version)) => semver::Version::parse(version)
            .map(Some)
            .map_err(Error::SemVersion),
        Some(_) => Err(Error::InvalidOpenapiSchemaError),
    }
}

/// Version required for the current specification: the base version (original, or current
/// when the original has none) bumped by `level`. A current version which is already
/// high enough is kept.
fn next_version(
    original: Option<semver::Version>,
    current: Option<semver::Version>,
    level: Level,
) -> semver::Version {
    let target = match original.as_ref().or(current.as_ref()) {
        Some(base) => bump(base, level),
        None => semver::Version::new(0, 1, 0),
    };

    match current {
        Some(current) if current >= target => current,
        _ => target,
    }
}

fn bump(base: &semver::Version, level: Level) -> semver::Version {
    let mut version = base.clone();
    version.pre = semver::Prerelease::EMPTY;
    version.build = semver::BuildMetadata::EMPTY;

    // before 1.0.0 breaking changes bump the minor version
    let level = if version.major == 0 && level == Level::Major {
        Level::Minor
    } else {
        level
    };

    match level {
        Level::Major => {
            version.major += 1;
            version.minor = 0;
            version.patch = 0;
        }
        Level::Minor => {
            version.minor += 1;
            version.patch = 0;
        }
        Level::Patch => version.patch += 1,
    }

    version
}

fn extract_info(openapi: &Map<String, Value>) -> Result<&Map<String, Value>, Error> {
    openapi
        .get("info")
        .ok_or(Error::InvalidOpenapiSchemaError)?
        .as_object()
        .ok_or(Error::InvalidOpenapiSchemaError)
}

fn extract_info_mut(openapi: &mut Map<String, Value>) -> Result<&mut Map<String, Value>, Error> {
    openapi
        .get_mut("info")
        .ok_or(Error::InvalidOpenapiSchemaError)?
        .as_object_mut()
        .ok_or(Error::InvalidOpenapiSchemaError)
}

#[cfg(feature = "semver")]
fn extract_version(info: &Map<String, Value>, field_name: &str) -> Result<semver::Version, Error> {
    semver::Version::parse(
        info.get(field_name)
            .ok_or(Error::InvalidOpenapiSchemaError)?
            .as_str()
            .ok_or(Error::InvalidOpenapiSchemaError)?,
    )
    .map_err(Error::SemVersion)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_xversion_bump_major() {
        let recent = json!({
            "info": {
                "version": "0.0.8",
                "x-version-service1": "0.0.1",
                "x-version-service2": "1.0.0",
            }
        });

        let original = json!({
            "info": {
                "version": "0.0.8",
                "x-version-service1": "0.0.1",
                "x-version-service2": "0.5.0",
            }
        });

        let expected = json!({
            "info": {
                "version": "1.0.0",
                "x-version-service1": "0.0.1",
                "x-version-service2": "1.0.0",
            }
        });

        let mut schema = Schema::from_json(recent);

        let _result = Bumper::options(Schema::from_json(original))
            .with_kind(BumpKind::Xversion)
            .process(&mut schema);

        assert_eq!(schema.get_body().to_string(), expected.to_string());
    }

    #[test]
    fn test_xversion_bump_patch() {
        let recent = json!({
            "info": {
                "version": "0.0.8",
                "x-version-service1": "0.0.1",
                "x-version-service2": "0.5.1",
            }
        });

        let original = json!({
            "info": {
                "version": "0.0.8",
                "x-version-service1": "0.0.1",
                "x-version-service2": "0.5.0",
            }
        });

        let expected = json!({
            "info": {
                "version": "0.0.9",
                "x-version-service1": "0.0.1",
                "x-version-service2": "0.5.1",
            }
        });

        let mut schema = Schema::from_json(recent);

        let _result = Bumper::options(Schema::from_json(original))
            .with_kind(BumpKind::Xversion)
            .process(&mut schema);

        assert_eq!(schema.get_body().to_string(), expected.to_string());
    }

    #[test]
    fn test_xversion_bump_minor() {
        let recent = json!({
            "info": {
                "version": "0.0.8",
                "x-version-service1": "0.0.1",
                "x-version-service2": "0.6.0",
            }
        });

        let original = json!({
            "info": {
                "version": "0.0.8",
                "x-version-service1": "0.0.1",
                "x-version-service2": "0.5.0",
            }
        });

        let expected = json!({
            "info": {
                "version": "0.1.0",
                "x-version-service1": "0.0.1",
                "x-version-service2": "0.6.0",
            }
        });

        let mut schema = Schema::from_json(recent);

        let _result = Bumper::options(Schema::from_json(original))
            .with_kind(BumpKind::Xversion)
            .process(&mut schema);

        assert_eq!(schema.get_body().to_string(), expected.to_string());
    }

    fn semantic_spec(version: Option<&str>, with_endpoint: bool) -> Value {
        let mut spec = json!({
            "openapi": "3.0.3",
            "info": {"title": "Test"},
            "paths": {},
        });
        if let Some(version) = version {
            spec["info"]["version"] = json!(version);
        }
        if with_endpoint {
            spec["paths"]["/users"] = json!({"get": {"responses": {"200": {"description": "ok"}}}});
        }
        spec
    }

    fn semantic_bump(original: Value, current: Value) -> Result<Value, Error> {
        let mut schema = Schema::from_json(current);
        Bumper::options(Schema::from_json(original))
            .with_kind(BumpKind::Semantic)
            .process(&mut schema)?;
        Ok(schema.get_body().clone())
    }

    #[test]
    fn test_semantic_identical_specs_are_untouched() {
        let spec = semantic_spec(Some("1.2.0"), true);
        assert_eq!(semantic_bump(spec.clone(), spec.clone()).unwrap(), spec);
    }

    #[test]
    fn test_semantic_minor_bump_writes_changelog() {
        let result = semantic_bump(
            semantic_spec(Some("1.2.3"), false),
            semantic_spec(Some("1.2.3"), true),
        )
        .unwrap();
        assert_eq!(result["info"]["version"], json!("1.3.0"));
        assert_eq!(
            result["info"]["x-version-changelog"],
            json!(["[MINOR] added endpoint GET /users"])
        );
    }

    #[test]
    fn test_semantic_changelog_is_overwritten() {
        let mut current = semantic_spec(Some("1.0.0"), true);
        current["info"]["x-version-changelog"] = json!(["[PATCH] old entry"]);
        let result = semantic_bump(semantic_spec(Some("1.0.0"), false), current).unwrap();
        assert_eq!(
            result["info"]["x-version-changelog"],
            json!(["[MINOR] added endpoint GET /users"])
        );
    }

    #[test]
    fn test_semantic_major_bump() {
        let result = semantic_bump(
            semantic_spec(Some("1.2.3"), true),
            semantic_spec(Some("1.2.3"), false),
        )
        .unwrap();
        assert_eq!(result["info"]["version"], json!("2.0.0"));
    }

    #[test]
    fn test_semantic_breaking_change_before_1_0_bumps_minor() {
        let result = semantic_bump(
            semantic_spec(Some("0.3.2"), true),
            semantic_spec(Some("0.3.2"), false),
        )
        .unwrap();
        assert_eq!(result["info"]["version"], json!("0.4.0"));
    }

    #[test]
    fn test_semantic_patch_bump() {
        let mut current = semantic_spec(Some("1.2.3"), true);
        current["info"]["description"] = json!("docs");
        let result = semantic_bump(semantic_spec(Some("1.2.3"), true), current).unwrap();
        assert_eq!(result["info"]["version"], json!("1.2.4"));
    }

    #[test]
    fn test_semantic_keeps_sufficient_manual_bump() {
        let result = semantic_bump(
            semantic_spec(Some("1.2.0"), false),
            semantic_spec(Some("2.0.0"), true),
        )
        .unwrap();
        assert_eq!(result["info"]["version"], json!("2.0.0"));
    }

    #[test]
    fn test_semantic_overrides_insufficient_manual_bump() {
        let result = semantic_bump(
            semantic_spec(Some("1.2.0"), true),
            semantic_spec(Some("1.3.0"), false),
        )
        .unwrap();
        assert_eq!(result["info"]["version"], json!("2.0.0"));
    }

    #[test]
    fn test_semantic_missing_original_version_bumps_current() {
        let result = semantic_bump(
            semantic_spec(None, false),
            semantic_spec(Some("1.0.0"), true),
        )
        .unwrap();
        assert_eq!(result["info"]["version"], json!("1.1.0"));
    }

    #[test]
    fn test_semantic_missing_versions_start_at_0_1_0() {
        let result = semantic_bump(semantic_spec(None, true), semantic_spec(None, false)).unwrap();
        assert_eq!(result["info"]["version"], json!("0.1.0"));
    }

    #[test]
    fn test_semantic_invalid_version_is_error() {
        let result = semantic_bump(
            semantic_spec(Some("v1"), false),
            semantic_spec(Some("v1"), true),
        );
        assert!(matches!(result, Err(Error::SemVersion(_))));
    }

    #[test]
    fn test_semantic_uses_compared_schema() {
        let mut schema = Schema::from_json(semantic_spec(Some("1.0.0"), false));
        Bumper::options(Schema::from_json(semantic_spec(Some("1.0.0"), false)))
            .with_kind(BumpKind::Semantic)
            .with_compared(Some(Schema::from_json(semantic_spec(Some("1.0.0"), true))))
            .process(&mut schema)
            .unwrap();
        assert_eq!(schema.get_body()["info"]["version"], json!("1.1.0"));
        assert_eq!(schema.get_body()["paths"], json!({}));
    }
}
