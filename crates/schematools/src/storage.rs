use std::collections::HashMap;

use crate::schema::Schema;
use crate::Client;
use serde_json::Value;
use url::Url;

pub struct SchemaStorage {
    pub schemas: HashMap<Url, Schema>,
}

impl SchemaStorage {
    pub fn new(schema: &Schema, client: &Client) -> Self {
        Self {
            // saves also schema to storage
            // replaces all refs to absolutes
            schemas: extract_schemas(&[(schema, false)], client),
        }
    }

    /// Like [`SchemaStorage::new`], but resolves only local (`file://`) external references;
    /// remote ones are left unresolved, so no network access is needed.
    pub fn new_local(schema: &Schema, client: &Client) -> Self {
        Self {
            schemas: extract_schemas(&[(schema, true)], client),
        }
    }

    pub fn new_multi(schemas: &[&Schema], client: &Client) -> Self {
        let schemas: Vec<(&Schema, bool)> = schemas.iter().map(|s| (*s, false)).collect();
        Self {
            schemas: extract_schemas(&schemas, client),
        }
    }

    /// Like [`SchemaStorage::new_multi`], with a flag per schema: `true` resolves only local
    /// (`file://`) external references of that schema (see [`SchemaStorage::new_local`]).
    pub fn new_multi_local(schemas: &[(&Schema, bool)], client: &Client) -> Self {
        Self {
            schemas: extract_schemas(schemas, client),
        }
    }
}

fn extract_schemas(schemas: &[(&Schema, bool)], client: &Client) -> HashMap<Url, Schema> {
    let mut resolved: HashMap<Url, Schema> = HashMap::new();

    // load everything we need
    for &(original, local_only) in schemas {
        let url = original.get_url();

        // skip already resolved schemas
        if resolved.contains_key(url) {
            continue;
        }

        let schema = (*original).clone();
        resolved.insert(url.clone(), schema);

        log::trace!("extracting: {}", url);

        // resolve external references
        resolve_externals(
            &mut resolved,
            original.get_url(),
            original.get_body(),
            client,
            local_only,
        );
    }

    // absolutize refs
    resolved
        .into_iter()
        .map(|(url, mut schema)| {
            absolutize_refs(&url, schema.get_body_mut());

            (url, schema)
        })
        .collect()
}

fn resolve_externals(
    resolved: &mut HashMap<Url, Schema>,
    base: &Url,
    schema: &Value,
    client: &Client,
    local_only: bool,
) {
    match schema {
        Value::Object(ref map) => {
            if let Some(Value::String(reference)) = map.get("$ref") {
                if let Some(file) = ref_to_file_url(base, reference) {
                    if !local_only || file.scheme() == "file" {
                        try_resolve_external(resolved, file, client, local_only);
                    }
                }
            } else {
                for (_, value) in map.into_iter() {
                    resolve_externals(resolved, base, value, client, local_only);
                }
            }
        }
        Value::Array(a) => {
            for x in a.iter() {
                resolve_externals(resolved, base, x, client, local_only);
            }
        }
        _ => {}
    };
}

fn try_resolve_external(
    resolved: &mut HashMap<Url, Schema>,
    file: Url,
    client: &Client,
    local_only: bool,
) {
    if resolved.contains_key(&file) {
        return;
    }

    let schema = Schema::load_url_with_client(file.clone(), client).unwrap();
    resolved.insert(file, schema.clone());

    resolve_externals(
        resolved,
        schema.get_url(),
        schema.get_body(),
        client,
        local_only,
    );
}

fn absolutize_refs(current: &Url, root: &mut Value) {
    match root {
        Value::Object(ref mut map) => {
            if let Some(Value::String(reference)) = map.get_mut("$ref") {
                // todo: not sure about unwrap
                let mut absolute = ref_to_url(current, reference).unwrap().to_string();
                std::mem::swap(reference, &mut absolute);
            } else {
                for (key, value) in map.into_iter() {
                    if key == "discriminator" && value["mapping"].is_object() {
                        process_discriminator(current, &mut value["mapping"]);
                    } else {
                        absolutize_refs(current, value);
                    }
                }
            }
        }
        Value::Array(ref mut a) => {
            for x in a.iter_mut() {
                absolutize_refs(current, x);
            }
        }
        _ => {}
    };
}

fn process_discriminator(current: &Url, data: &mut Value) {
    if let Value::Object(mapping) = data {
        for (_, value) in mapping.into_iter() {
            if let Value::String(reference) = value {
                let mut absolute = ref_to_url(current, reference).unwrap().to_string();
                std::mem::swap(reference, &mut absolute);
            }
        }
    }
}

pub fn ref_to_url(base: &Url, reference: &str) -> Option<Url> {
    if reference.find("://").map(|p| p > 0).unwrap_or(false)
        || reference.find("//").map(|p| p == 0).unwrap_or(false)
    {
        Url::parse(reference).ok()
    } else {
        base.join(reference).ok()
    }
}

fn ref_to_file_url(base: &Url, reference: &str) -> Option<Url> {
    ref_to_url(base, reference).map(|mut u| {
        u.set_fragment(None);
        u
    })
}
