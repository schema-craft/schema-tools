//! Semantic diff of two OpenAPI 3.x documents, used by `BumpKind::Semantic`.
//!
//! Compatibility of a schema depends on the direction of the data flow:
//! a request contract may only get looser (the server accepts more),
//! a response contract may only get stricter (the server guarantees more).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;

use serde_json::{Map, Value};

use crate::error::Error;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Patch,
    Minor,
    Major,
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Level::Patch => "PATCH",
            Level::Minor => "MINOR",
            Level::Major => "MAJOR",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub level: Level,
    pub message: String,
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.level, self.message)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
enum Direction {
    Request,
    Response,
}

impl Direction {
    /// Level of a change which makes the contract accept more.
    fn loosen(self) -> Level {
        match self {
            Direction::Request => Level::Minor,
            Direction::Response => Level::Major,
        }
    }

    /// Level of a change which makes the contract accept less.
    fn tighten(self) -> Level {
        match self {
            Direction::Request => Level::Major,
            Direction::Response => Level::Minor,
        }
    }

    fn level(self, tighter: bool) -> Level {
        if tighter {
            self.tighten()
        } else {
            self.loosen()
        }
    }
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Direction::Request => "request",
            Direction::Response => "response",
        })
    }
}

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// `info` keys which are produced by the bump itself and never compared.
const EXCLUDED_INFO_KEYS: [&str; 2] = ["version", "x-version-changelog"];

const UPPER_BOUNDS: [&str; 4] = ["maxLength", "maxItems", "maxProperties", "maximum"];
const LOWER_BOUNDS: [&str; 4] = ["minLength", "minItems", "minProperties", "minimum"];

/// Compares two OpenAPI 3.x documents and returns detected changes,
/// sorted from the most severe. An empty result means the documents are equivalent.
pub fn diff(original: &Value, current: &Value) -> Result<Vec<Change>, Error> {
    check_openapi_version(original)?;
    check_openapi_version(current)?;

    let mut differ = Differ {
        old: original,
        new: current,
        changes: vec![],
        covered: vec![],
        visited: HashSet::new(),
        renamed_paths: vec![],
    };
    differ.document();

    let Differ {
        mut changes,
        mut covered,
        renamed_paths,
        ..
    } = differ;

    let mut old = original.clone();
    let mut new = current.clone();
    strip_excluded(&mut old);
    strip_excluded(&mut new);

    // align renamed paths so that their content is compared key by key
    for (old_raw, new_raw) in &renamed_paths {
        if let Some(paths) = old.get_mut("paths").and_then(Value::as_object_mut) {
            if let Some(item) = paths.remove(old_raw) {
                paths.insert(new_raw.clone(), item);
            }
        }
        let (old_ptr, new_ptr) = (child("/paths", old_raw), child("/paths", new_raw));
        let moved: Vec<String> = covered
            .iter()
            .filter_map(|c| {
                c.strip_prefix(&old_ptr)
                    .filter(|rest| rest.is_empty() || rest.starts_with('/'))
            })
            .map(|rest| format!("{new_ptr}{rest}"))
            .collect();
        covered.extend(moved);
    }

    let mut generic = vec![];
    generic_diff(&old, &new, "", "", &mut generic);

    changes.extend(
        generic
            .into_iter()
            .filter(|(_, ptr)| !covered.iter().any(|c| is_within(ptr, c)))
            .map(|(message, _)| Change {
                level: Level::Patch,
                message,
            }),
    );

    changes.sort_by(|a, b| {
        b.level
            .cmp(&a.level)
            .then_with(|| a.message.cmp(&b.message))
    });
    changes.dedup();

    Ok(changes)
}

fn check_openapi_version(doc: &Value) -> Result<(), Error> {
    match doc.get("openapi").and_then(Value::as_str) {
        Some(version) if version.starts_with("3.") => Ok(()),
        Some(version) => Err(Error::UnsupportedOpenapiVersion(version.to_string())),
        None => Err(Error::UnsupportedOpenapiVersion(
            doc.get("swagger")
                .and_then(Value::as_str)
                .map(|v| format!("swagger {v}"))
                .unwrap_or_else(|| "unknown".to_string()),
        )),
    }
}

fn strip_excluded(doc: &mut Value) {
    if let Some(info) = doc.get_mut("info").and_then(Value::as_object_mut) {
        for key in EXCLUDED_INFO_KEYS {
            info.remove(key);
        }
    }
}

struct Differ<'a> {
    old: &'a Value,
    new: &'a Value,
    changes: Vec<Change>,
    /// JSON pointers already explained by semantic changes; generic PATCH entries
    /// inside them are suppressed.
    covered: Vec<String>,
    /// Pairs of schemas already compared (guards against recursive schemas).
    visited: HashSet<(String, String, Direction)>,
    /// Paths matched despite different parameter names: `(original, current)`.
    renamed_paths: Vec<(String, String)>,
}

struct PathEntry<'a> {
    raw: &'a str,
    raw_ptr: String,
    ptr: String,
    item: &'a Value,
}

struct Side<'a> {
    path: &'a str,
    item: &'a Value,
    item_ptr: String,
    op: &'a Value,
    op_ptr: String,
}

struct Param<'a> {
    value: &'a Value,
    ptr: String,
    name: String,
    location: String,
}

impl<'a> Differ<'a> {
    fn report<S: AsRef<str>>(&mut self, level: Level, message: String, covers: &[S]) {
        self.changes.push(Change { level, message });
        self.cover(covers);
    }

    fn cover<S: AsRef<str>>(&mut self, covers: &[S]) {
        self.covered.extend(
            covers
                .iter()
                .map(AsRef::as_ref)
                .filter(|p| !p.is_empty())
                .map(String::from),
        );
    }

    fn document(&mut self) {
        let (old, new) = (self.old, self.new);
        self.servers(old.get("servers"), new.get("servers"), "", "", "API");
        self.paths();
        self.security_schemes();
    }

    fn servers(
        &mut self,
        old: Option<&Value>,
        new: Option<&Value>,
        old_parent: &str,
        new_parent: &str,
        context: &str,
    ) {
        if !set_eq(&normalize_servers(old), &normalize_servers(new)) {
            self.report(
                Level::Minor,
                format!("changed servers of {context}"),
                &[child(old_parent, "servers"), child(new_parent, "servers")],
            );
        }
    }

    fn paths(&mut self) {
        let old_paths = path_map(self.old);
        let new_paths = path_map(self.new);
        let keys: BTreeSet<&String> = old_paths.keys().chain(new_paths.keys()).collect();

        for key in keys {
            match (old_paths.get(key), new_paths.get(key)) {
                (Some(o), Some(n)) => self.path_item(o, n),
                (Some(o), None) => {
                    self.path_presence(o, Level::Major, "removed");
                }
                (None, Some(n)) => {
                    self.path_presence(n, Level::Minor, "added");
                }
                (None, None) => {}
            }
        }
    }

    fn path_presence(&mut self, entry: &PathEntry<'a>, level: Level, verb: &str) {
        let methods = methods(entry.item);
        if methods.is_empty() {
            self.report(
                Level::Patch,
                format!("{verb} path {}", entry.raw),
                &[&entry.raw_ptr],
            );
        }
        for method in methods {
            self.report(
                level,
                format!("{verb} endpoint {} {}", method.to_uppercase(), entry.raw),
                &[child(&entry.ptr, method)],
            );
        }
        self.cover(&[&entry.raw_ptr, &entry.ptr]);
    }

    fn path_item(&mut self, o: &PathEntry<'a>, n: &PathEntry<'a>) {
        if o.raw != n.raw {
            self.report::<&str>(
                Level::Patch,
                format!("renamed path parameters in {} to {}", o.raw, n.raw),
                &[],
            );
            self.renamed_paths
                .push((o.raw.to_string(), n.raw.to_string()));
        }

        self.servers(
            o.item.get("servers"),
            n.item.get("servers"),
            &o.ptr,
            &n.ptr,
            &format!("path {}", n.raw),
        );

        for method in METHODS {
            let old_op = o.item.get(method).filter(|v| v.is_object());
            let new_op = n.item.get(method).filter(|v| v.is_object());
            let label = format!("{} {}", method.to_uppercase(), n.raw);

            match (old_op, new_op) {
                (Some(old_op), Some(new_op)) => {
                    let old_side = Side {
                        path: o.raw,
                        item: o.item,
                        item_ptr: o.ptr.clone(),
                        op: old_op,
                        op_ptr: child(&o.ptr, method),
                    };
                    let new_side = Side {
                        path: n.raw,
                        item: n.item,
                        item_ptr: n.ptr.clone(),
                        op: new_op,
                        op_ptr: child(&n.ptr, method),
                    };
                    self.operation(&old_side, &new_side, &label);
                }
                (Some(_), None) => self.report(
                    Level::Major,
                    format!("removed endpoint {} {}", method.to_uppercase(), o.raw),
                    &[child(&o.ptr, method)],
                ),
                (None, Some(_)) => self.report(
                    Level::Minor,
                    format!("added endpoint {label}"),
                    &[child(&n.ptr, method)],
                ),
                (None, None) => {}
            }
        }
    }

    fn operation(&mut self, o: &Side<'a>, n: &Side<'a>, label: &str) {
        let deprecated = |side: &Side| {
            side.op
                .get("deprecated")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        match (deprecated(o), deprecated(n)) {
            (false, true) => self.report(
                Level::Minor,
                format!("deprecated endpoint {label}"),
                &[
                    child(&o.op_ptr, "deprecated"),
                    child(&n.op_ptr, "deprecated"),
                ],
            ),
            (true, false) => self.report(
                Level::Minor,
                format!("removed deprecation of endpoint {label}"),
                &[
                    child(&o.op_ptr, "deprecated"),
                    child(&n.op_ptr, "deprecated"),
                ],
            ),
            _ => {}
        }

        self.parameters(o, n, label);
        self.request_body(o, n, label);
        self.responses(o, n, label);
        self.security(o, n, label);
        self.servers(
            o.op.get("servers"),
            n.op.get("servers"),
            &o.op_ptr,
            &n.op_ptr,
            &format!("endpoint {label}"),
        );
    }

    fn parameters(&mut self, o: &Side<'a>, n: &Side<'a>, label: &str) {
        let old_params = params(self.old, o);
        let new_params = params(self.new, n);
        let keys: BTreeSet<&(String, String)> =
            old_params.keys().chain(new_params.keys()).collect();

        for key in keys {
            match (old_params.get(key), new_params.get(key)) {
                (Some(p), None) => self.report(
                    Level::Major,
                    format!("removed {} parameter '{}' from {label}", p.location, p.name),
                    &[&p.ptr],
                ),
                (None, Some(p)) => {
                    if param_required(p) {
                        self.report(
                            Level::Major,
                            format!(
                                "added required {} parameter '{}' to {label}",
                                p.location, p.name
                            ),
                            &[&p.ptr],
                        )
                    } else {
                        self.report(
                            Level::Minor,
                            format!(
                                "added optional {} parameter '{}' to {label}",
                                p.location, p.name
                            ),
                            &[&p.ptr],
                        )
                    }
                }
                (Some(a), Some(b)) => self.parameter(a, b, label),
                (None, None) => {}
            }
        }
    }

    fn parameter(&mut self, a: &Param<'a>, b: &Param<'a>, label: &str) {
        if a.name != b.name {
            self.report(
                Level::Patch,
                format!(
                    "renamed path parameter '{}' to '{}' in {label}",
                    a.name, b.name
                ),
                &[child(&a.ptr, "name"), child(&b.ptr, "name")],
            );
        }

        let context = format!("{} parameter '{}' of {label}", b.location, b.name);

        match (param_required(a), param_required(b)) {
            (false, true) => self.report(
                Level::Major,
                format!("{context} became required"),
                &[child(&a.ptr, "required"), child(&b.ptr, "required")],
            ),
            (true, false) => self.report(
                Level::Minor,
                format!("{context} became optional"),
                &[child(&a.ptr, "required"), child(&b.ptr, "required")],
            ),
            _ => {}
        }

        if param_style(a) != param_style(b) {
            self.report(
                Level::Major,
                format!("changed serialization of {context}"),
                &[
                    child(&a.ptr, "style"),
                    child(&b.ptr, "style"),
                    child(&a.ptr, "explode"),
                    child(&b.ptr, "explode"),
                ],
            );
        }

        let (old_ptr, new_ptr) = (child(&a.ptr, "schema"), child(&b.ptr, "schema"));
        match (a.value.get("schema"), b.value.get("schema")) {
            (Some(x), Some(y)) => self.schema(x, &old_ptr, y, &new_ptr, Direction::Request),
            (None, None) => {}
            _ => self.report(
                Level::Major,
                format!("changed schema of {context}"),
                &[old_ptr, new_ptr],
            ),
        }

        if a.value.get("content").is_some() || b.value.get("content").is_some() {
            self.content(
                a.value.get("content"),
                &child(&a.ptr, "content"),
                b.value.get("content"),
                &child(&b.ptr, "content"),
                Direction::Request,
                &context,
            );
        }
    }

    fn request_body(&mut self, o: &Side<'a>, n: &Side<'a>, label: &str) {
        let old_raw = child(&o.op_ptr, "requestBody");
        let new_raw = child(&n.op_ptr, "requestBody");
        let old_body =
            o.op.get("requestBody")
                .map(|b| resolve(self.old, b, &old_raw));
        let new_body =
            n.op.get("requestBody")
                .map(|b| resolve(self.new, b, &new_raw));
        let required = |b: &Value| b.get("required").and_then(Value::as_bool).unwrap_or(false);

        match (old_body, new_body) {
            (None, None) => {}
            (Some((_, ptr)), None) => self.report(
                Level::Major,
                format!("removed request body from {label}"),
                &[ptr, old_raw],
            ),
            (None, Some((body, ptr))) => {
                if required(body) {
                    self.report(
                        Level::Major,
                        format!("added required request body to {label}"),
                        &[ptr, new_raw],
                    )
                } else {
                    self.report(
                        Level::Minor,
                        format!("added optional request body to {label}"),
                        &[ptr, new_raw],
                    )
                }
            }
            (Some((a, ap)), Some((b, bp))) => {
                match (required(a), required(b)) {
                    (false, true) => self.report(
                        Level::Major,
                        format!("request body of {label} became required"),
                        &[child(&ap, "required"), child(&bp, "required")],
                    ),
                    (true, false) => self.report(
                        Level::Minor,
                        format!("request body of {label} became optional"),
                        &[child(&ap, "required"), child(&bp, "required")],
                    ),
                    _ => {}
                }

                self.content(
                    a.get("content"),
                    &child(&ap, "content"),
                    b.get("content"),
                    &child(&bp, "content"),
                    Direction::Request,
                    &format!("request body of {label}"),
                );
            }
        }
    }

    fn content(
        &mut self,
        old: Option<&'a Value>,
        old_ptr: &str,
        new: Option<&'a Value>,
        new_ptr: &str,
        dir: Direction,
        what: &str,
    ) {
        let old_media = lowercase_map(old);
        let new_media = lowercase_map(new);
        let keys: BTreeSet<&String> = old_media.keys().chain(new_media.keys()).collect();

        for key in keys {
            match (old_media.get(key), new_media.get(key)) {
                (Some((raw, _)), None) => self.report(
                    Level::Major,
                    format!("removed media type '{raw}' from {what}"),
                    &[child(old_ptr, raw)],
                ),
                (None, Some((raw, _))) => self.report(
                    Level::Minor,
                    format!("added media type '{raw}' to {what}"),
                    &[child(new_ptr, raw)],
                ),
                (Some((old_raw, a)), Some((new_raw, b))) => {
                    let ap = child(&child(old_ptr, old_raw), "schema");
                    let bp = child(&child(new_ptr, new_raw), "schema");
                    match (a.get("schema"), b.get("schema")) {
                        (Some(x), Some(y)) => self.schema(x, &ap, y, &bp, dir),
                        (None, None) => {}
                        (None, Some(_)) => self.report(
                            dir.tighten(),
                            format!("added schema to media type '{new_raw}' of {what}"),
                            &[ap, bp],
                        ),
                        (Some(_), None) => self.report(
                            dir.loosen(),
                            format!("removed schema from media type '{new_raw}' of {what}"),
                            &[ap, bp],
                        ),
                    }
                }
                (None, None) => {}
            }
        }
    }

    fn responses(&mut self, o: &Side<'a>, n: &Side<'a>, label: &str) {
        let old_ptr = child(&o.op_ptr, "responses");
        let new_ptr = child(&n.op_ptr, "responses");
        let codes = |v: Option<&'a Value>| -> BTreeMap<String, (&'a str, &'a Value)> {
            v.and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| (k.to_ascii_uppercase(), (k.as_str(), v)))
                        .collect()
                })
                .unwrap_or_default()
        };
        let old_codes = codes(o.op.get("responses"));
        let new_codes = codes(n.op.get("responses"));
        let keys: BTreeSet<&String> = old_codes.keys().chain(new_codes.keys()).collect();

        for key in keys {
            match (old_codes.get(key), new_codes.get(key)) {
                (Some((raw, _)), None) => self.report(
                    Level::Major,
                    format!("removed response {raw} from {label}"),
                    &[child(&old_ptr, raw)],
                ),
                (None, Some((raw, _))) => self.report(
                    Level::Minor,
                    format!("added response {raw} to {label}"),
                    &[child(&new_ptr, raw)],
                ),
                (Some((old_raw, a)), Some((new_raw, b))) => {
                    let (a, ap) = resolve(self.old, a, &child(&old_ptr, old_raw));
                    let (b, bp) = resolve(self.new, b, &child(&new_ptr, new_raw));
                    let what = format!("response {new_raw} of {label}");

                    self.content(
                        a.get("content"),
                        &child(&ap, "content"),
                        b.get("content"),
                        &child(&bp, "content"),
                        Direction::Response,
                        &what,
                    );
                    self.headers(a, &ap, b, &bp, &what);
                }
                (None, None) => {}
            }
        }
    }

    fn headers(&mut self, a: &'a Value, ap: &str, b: &'a Value, bp: &str, what: &str) {
        let (ap, bp) = (child(ap, "headers"), child(bp, "headers"));
        let old_headers = lowercase_map(a.get("headers"));
        let new_headers = lowercase_map(b.get("headers"));
        let keys: BTreeSet<&String> = old_headers.keys().chain(new_headers.keys()).collect();
        let required = |h: &Value| h.get("required").and_then(Value::as_bool).unwrap_or(false);

        for key in keys {
            match (old_headers.get(key), new_headers.get(key)) {
                (Some((raw, _)), None) => self.report(
                    Level::Major,
                    format!("removed header '{raw}' from {what}"),
                    &[child(&ap, raw)],
                ),
                (None, Some((raw, _))) => self.report(
                    Level::Minor,
                    format!("added header '{raw}' to {what}"),
                    &[child(&bp, raw)],
                ),
                (Some((old_raw, x)), Some((new_raw, y))) => {
                    let (x, xp) = resolve(self.old, x, &child(&ap, old_raw));
                    let (y, yp) = resolve(self.new, y, &child(&bp, new_raw));
                    let context = format!("header '{new_raw}' of {what}");

                    match (required(x), required(y)) {
                        (false, true) => self.report(
                            Level::Minor,
                            format!("{context} became required"),
                            &[child(&xp, "required"), child(&yp, "required")],
                        ),
                        (true, false) => self.report(
                            Level::Major,
                            format!("{context} became optional"),
                            &[child(&xp, "required"), child(&yp, "required")],
                        ),
                        _ => {}
                    }

                    let (xs, ys) = (child(&xp, "schema"), child(&yp, "schema"));
                    match (x.get("schema"), y.get("schema")) {
                        (Some(s), Some(t)) => self.schema(s, &xs, t, &ys, Direction::Response),
                        (None, None) => {}
                        _ => self.report(
                            Level::Major,
                            format!("changed schema of {context}"),
                            &[xs, ys],
                        ),
                    }
                }
                (None, None) => {}
            }
        }
    }

    fn security(&mut self, o: &Side<'a>, n: &Side<'a>, label: &str) {
        let (old_reqs, old_ptr) = effective_security(self.old, o);
        let (new_reqs, new_ptr) = effective_security(self.new, n);

        if old_reqs == new_reqs {
            return;
        }

        let anonymous =
            |reqs: &BTreeSet<Requirement>| reqs.is_empty() || reqs.contains(&BTreeMap::new());
        let (old_anon, new_anon) = (anonymous(&old_reqs), anonymous(&new_reqs));
        let covers = [&old_ptr, &new_ptr];

        let introduced = old_anon && !new_anon;
        if introduced {
            self.report(
                Level::Major,
                format!("introduced required authentication for {label}"),
                &covers,
            );
        } else if !old_anon && new_anon {
            self.report(
                Level::Minor,
                format!("authentication became optional for {label}"),
                &covers,
            );
        }

        for req in old_reqs.difference(&new_reqs).filter(|r| !r.is_empty()) {
            let level = if new_anon { Level::Minor } else { Level::Major };
            self.report(
                level,
                format!(
                    "removed security requirement {} from {label}",
                    format_requirement(req)
                ),
                &covers,
            );
        }

        if !introduced {
            for req in new_reqs.difference(&old_reqs).filter(|r| !r.is_empty()) {
                self.report(
                    Level::Minor,
                    format!(
                        "added alternative security requirement {} to {label}",
                        format_requirement(req)
                    ),
                    &covers,
                );
            }
        }
    }

    fn security_schemes(&mut self) {
        let base = "/components/securitySchemes";
        let old = self.old.pointer(base).and_then(Value::as_object);
        let new = self.new.pointer(base).and_then(Value::as_object);
        let (Some(old), Some(new)) = (old, new) else {
            if let Some(old) = old {
                for name in old.keys() {
                    self.report(
                        Level::Major,
                        format!("removed security scheme '{name}'"),
                        &[child(base, name)],
                    );
                }
            }
            return;
        };

        for (name, a) in old {
            let ptr = child(base, name);
            match new.get(name) {
                None => self.report(
                    Level::Major,
                    format!("removed security scheme '{name}'"),
                    &[&ptr],
                ),
                Some(b) => {
                    let (a, ap) = resolve(self.old, a, &ptr);
                    let (b, bp) = resolve(self.new, b, &ptr);
                    if normalize_security_scheme(a) != normalize_security_scheme(b) {
                        self.report(
                            Level::Major,
                            format!("changed security scheme '{name}'"),
                            &[ap, bp],
                        );
                    }
                }
            }
        }
    }

    fn schema(
        &mut self,
        old: &'a Value,
        old_ptr: &str,
        new: &'a Value,
        new_ptr: &str,
        dir: Direction,
    ) {
        let (old, op) = resolve(self.old, old, old_ptr);
        let (new, np) = resolve(self.new, new, new_ptr);

        if !self.visited.insert((op.clone(), np.clone(), dir)) {
            return;
        }

        let old_ref = old.get("$ref").and_then(Value::as_str);
        let new_ref = new.get("$ref").and_then(Value::as_str);
        if old_ref.is_some() || new_ref.is_some() {
            if old_ref != new_ref {
                self.report(
                    Level::Major,
                    format!("changed {dir} schema reference at {np}"),
                    &[&op, &np],
                );
            }
            return;
        }

        if !(old.is_object() && new.is_object()) {
            if old != new {
                self.report(
                    Level::Major,
                    format!("changed {dir} schema at {np}"),
                    &[&op, &np],
                );
            }
            return;
        }

        let ov = View::build(self.old, old, &op, dir);
        let nv = View::build(self.new, new, &np, dir);
        let pair = Pair {
            ov: &ov,
            op: &op,
            nv: &nv,
            np: &np,
            dir,
        };

        self.schema_type(&pair);
        self.schema_keywords(&pair);
        self.schema_enum(&pair);
        self.schema_bounds(&pair);
        self.schema_object(&pair);
        self.schema_items(&pair);
        self.schema_compositions(&pair);
    }

    fn schema_type(&mut self, p: &Pair<'_, 'a>) {
        let covers = p.covers(&["type", "nullable"]);
        let (dir, np) = (p.dir, p.np);

        match (type_set(p.ov), type_set(p.nv)) {
            (None, None) => {}
            (Some(_), None) => self.report(
                dir.loosen(),
                format!("removed type constraint from {dir} schema at {np}"),
                &covers,
            ),
            (None, Some(t)) => self.report(
                dir.tighten(),
                format!(
                    "added type constraint {} to {dir} schema at {np}",
                    format_set(&t)
                ),
                &covers,
            ),
            (Some(a), Some(b)) => {
                let non_null = |s: &BTreeSet<String>| -> BTreeSet<String> {
                    s.iter().filter(|t| *t != "null").cloned().collect()
                };
                let (an, bn) = (non_null(&a), non_null(&b));
                if an != bn {
                    self.report(
                        Level::Major,
                        format!(
                            "changed type from {} to {} in {dir} schema at {np}",
                            format_set(&an),
                            format_set(&bn)
                        ),
                        &covers,
                    );
                }
                match (a.contains("null"), b.contains("null")) {
                    (false, true) => self.report(
                        dir.loosen(),
                        format!("{dir} schema at {np} became nullable"),
                        &covers,
                    ),
                    (true, false) => self.report(
                        dir.tighten(),
                        format!("{dir} schema at {np} became non-nullable"),
                        &covers,
                    ),
                    _ => {}
                }
            }
        }
    }

    fn schema_keywords(&mut self, p: &Pair<'_, 'a>) {
        let (dir, np) = (p.dir, p.np);

        // whether a changed regex is stricter or looser is not analysed; such a change
        // is assumed to be a correction of the format and treated as minor
        let (a, b) = (p.ov.get("pattern"), p.nv.get("pattern"));
        let level = match (a, b) {
            (None, Some(_)) => Some(dir.tighten()),
            (Some(_), None) => Some(dir.loosen()),
            (Some(x), Some(y)) if x != y => Some(Level::Minor),
            _ => None,
        };
        if let Some(level) = level {
            self.report(
                level,
                format!(
                    "changed pattern from {} to {} in {dir} schema at {np}",
                    show(a),
                    show(b)
                ),
                &p.covers(&["pattern"]),
            );
        }

        for key in ["format", "multipleOf", "not"] {
            let (a, b) = (p.ov.get(key), p.nv.get(key));
            if a != b {
                self.report(
                    Level::Major,
                    format!(
                        "changed {key} from {} to {} in {dir} schema at {np}",
                        show(a),
                        show(b)
                    ),
                    &p.covers(&[key]),
                );
            }
        }

        let discriminator =
            |v: &View<'a>| v.get("discriminator").and_then(|d| d.get("propertyName"));
        if discriminator(p.ov) != discriminator(p.nv) {
            self.report(
                Level::Major,
                format!(
                    "changed discriminator property from {} to {} in {dir} schema at {np}",
                    show(discriminator(p.ov)),
                    show(discriminator(p.nv))
                ),
                &p.covers(&["discriminator"]),
            );
        }

        let (a, b) = (p.ov.get("default"), p.nv.get("default"));
        if a != b {
            let level = match dir {
                Direction::Request => Level::Major,
                Direction::Response => Level::Patch,
            };
            self.report(
                level,
                format!(
                    "changed default value from {} to {} in {dir} schema at {np}",
                    show(a),
                    show(b)
                ),
                &p.covers(&["default"]),
            );
        }
    }

    fn schema_enum(&mut self, p: &Pair<'_, 'a>) {
        let covers = p.covers(&["enum", "const"]);
        let (dir, np) = (p.dir, p.np);

        match (enum_values(p.ov), enum_values(p.nv)) {
            (None, None) => {}
            (Some(_), None) => self.report(
                dir.loosen(),
                format!("removed enum restriction from {dir} schema at {np}"),
                &covers,
            ),
            (None, Some(_)) => self.report(
                dir.tighten(),
                format!("added enum restriction to {dir} schema at {np}"),
                &covers,
            ),
            (Some(a), Some(b)) => {
                for value in b.iter().filter(|v| !a.contains(v)) {
                    self.report(
                        dir.loosen(),
                        format!(
                            "added enum value {} to {dir} schema at {np}",
                            show(Some(value))
                        ),
                        &covers,
                    );
                }
                for value in a.iter().filter(|v| !b.contains(v)) {
                    self.report(
                        dir.tighten(),
                        format!(
                            "removed enum value {} from {dir} schema at {np}",
                            show(Some(value))
                        ),
                        &covers,
                    );
                }
            }
        }
    }

    fn schema_bounds(&mut self, p: &Pair<'_, 'a>) {
        for key in UPPER_BOUNDS {
            self.bound(p, key, true);
        }
        for key in LOWER_BOUNDS {
            self.bound(p, key, false);
        }
        for (key, upper) in [("exclusiveMaximum", true), ("exclusiveMinimum", false)] {
            let (a, b) = (p.ov.get(key), p.nv.get(key));
            if a.is_some_and(Value::is_boolean) || b.is_some_and(Value::is_boolean) {
                // OpenAPI 3.0: boolean modifier of maximum/minimum
                let flag = |v: Option<&Value>| v.and_then(Value::as_bool).unwrap_or(false);
                if flag(a) != flag(b) {
                    self.bound_change(p, key, flag(b));
                }
            } else {
                self.bound(p, key, upper);
            }
        }

        let unique = |v: &View| {
            v.get("uniqueItems")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let (a, b) = (unique(p.ov), unique(p.nv));
        if a != b {
            self.bound_change(p, "uniqueItems", b);
        }
    }

    fn bound(&mut self, p: &Pair<'_, 'a>, key: &str, upper: bool) {
        let (a, b) = (
            p.ov.get(key).and_then(Value::as_f64),
            p.nv.get(key).and_then(Value::as_f64),
        );
        let tighter = match (a, b) {
            (None, None) => return,
            (Some(_), None) => false,
            (None, Some(_)) => true,
            (Some(x), Some(y)) if x == y => return,
            (Some(x), Some(y)) => {
                if upper {
                    y < x
                } else {
                    y > x
                }
            }
        };
        self.bound_change(p, key, tighter);
    }

    fn bound_change(&mut self, p: &Pair<'_, 'a>, key: &str, tighter: bool) {
        let (dir, np) = (p.dir, p.np);
        self.report(
            dir.level(tighter),
            format!(
                "changed {key} from {} to {} in {dir} schema at {np}",
                show(p.ov.get(key)),
                show(p.nv.get(key))
            ),
            &p.covers(&[key]),
        );
    }

    fn schema_object(&mut self, p: &Pair<'_, 'a>) {
        let (ov, nv, dir, np) = (p.ov, p.nv, p.dir, p.np);
        let old_closed = matches!(additional(ov), Additional::Closed);
        let required_covers: Vec<&String> =
            ov.required_ptrs.iter().chain(&nv.required_ptrs).collect();

        let names: BTreeSet<&String> = ov
            .properties
            .keys()
            .chain(nv.properties.keys())
            .chain(&ov.required)
            .chain(&nv.required)
            .collect();

        for name in names {
            let (was_required, is_required) =
                (ov.required.contains(name), nv.required.contains(name));

            match (ov.properties.get(name), nv.properties.get(name)) {
                (Some((_, ptr)), None) => {
                    self.report(
                        Level::Major,
                        format!("removed property '{name}' from {dir} schema at {np}"),
                        &[ptr],
                    );
                    continue;
                }
                (None, Some((_, ptr))) => {
                    let mut level = if is_required {
                        dir.tighten()
                    } else {
                        Level::Minor
                    };
                    let mut suffix = "";
                    if dir == Direction::Response && old_closed {
                        level = Level::Major;
                        suffix = " (additionalProperties: false)";
                    }
                    self.report(
                        level,
                        format!(
                            "added {} property '{name}' to {dir} schema at {np}{suffix}",
                            if is_required { "required" } else { "optional" }
                        ),
                        &[ptr],
                    );
                    continue;
                }
                _ => {}
            }

            match (was_required, is_required) {
                (false, true) => self.report(
                    dir.tighten(),
                    format!("property '{name}' became required in {dir} schema at {np}"),
                    &required_covers,
                ),
                (true, false) => self.report(
                    dir.loosen(),
                    format!("property '{name}' became optional in {dir} schema at {np}"),
                    &required_covers,
                ),
                _ => {}
            }

            if let (Some((a, ap)), Some((b, bp))) =
                (ov.properties.get(name), nv.properties.get(name))
            {
                self.schema(a, ap, b, bp, dir);
            }
        }

        if ov.required != nv.required {
            self.cover(&required_covers);
        }

        let covers = p.covers(&["additionalProperties", "unevaluatedProperties"]);
        let message = |from: &str, to: &str| {
            format!("changed additionalProperties from {from} to {to} in {dir} schema at {np}")
        };

        match (additional(ov), additional(nv)) {
            (Additional::Schema(a, ap), Additional::Schema(b, bp)) => {
                self.schema(a, &ap, b, &bp, dir)
            }
            (a, b) => {
                let (from, to) = (a.rank(), b.rank());
                if from != to {
                    self.report(
                        dir.level(to < from),
                        message(a.describe(), b.describe()),
                        &covers,
                    );
                }
            }
        }
    }

    fn schema_items(&mut self, p: &Pair<'_, 'a>) {
        let (dir, np) = (p.dir, p.np);

        match (p.ov.keywords.get("items"), p.nv.keywords.get("items")) {
            (Some((a, ap)), Some((b, bp))) => self.schema(a, ap, b, bp, dir),
            (None, Some(_)) => self.report(
                dir.tighten(),
                format!("added items schema to {dir} schema at {np}"),
                &p.covers(&["items"]),
            ),
            (Some(_), None) => self.report(
                dir.loosen(),
                format!("removed items schema from {dir} schema at {np}"),
                &p.covers(&["items"]),
            ),
            (None, None) => {}
        }

        let prefix = |v: &View<'a>| {
            v.keywords
                .get("prefixItems")
                .and_then(|(v, p)| Some((v.as_array()?, p.clone())))
        };
        match (prefix(p.ov), prefix(p.nv)) {
            (Some((a, ap)), Some((b, bp))) if a.len() == b.len() => {
                for (i, (x, y)) in a.iter().zip(b).enumerate() {
                    self.schema(x, &format!("{ap}/{i}"), y, &format!("{bp}/{i}"), dir);
                }
            }
            (None, None) => {}
            _ => self.report(
                Level::Major,
                format!("changed prefixItems of {dir} schema at {np}"),
                &p.covers(&["prefixItems"]),
            ),
        }
    }

    fn schema_compositions(&mut self, p: &Pair<'_, 'a>) {
        let (dir, np) = (p.dir, p.np);

        for key in ["oneOf", "anyOf"] {
            let list = |v: &View<'a>| {
                v.keywords
                    .get(key)
                    .and_then(|(v, p)| Some((v.as_array()?, p.clone())))
            };

            match (list(p.ov), list(p.nv)) {
                (None, None) => {}
                (Some((a, ap)), Some((b, bp))) => self.variants(key, a, &ap, b, &bp, p),
                _ => self.report(
                    Level::Major,
                    format!("changed {key} composition of {dir} schema at {np}"),
                    &p.covers(&[key]),
                ),
            }
        }
    }

    fn variants(
        &mut self,
        key: &str,
        a: &'a [Value],
        ap: &str,
        b: &'a [Value],
        bp: &str,
        p: &Pair<'_, 'a>,
    ) {
        let (dir, np) = (p.dir, p.np);
        let discriminator = |v: &View<'a>| {
            v.get("discriminator")
                .and_then(|d| d.get("propertyName"))
                .and_then(Value::as_str)
        };
        let old_keys: Vec<_> = a
            .iter()
            .map(|v| variant_keys(self.old, v, discriminator(p.ov)))
            .collect();
        let new_keys: Vec<_> = b
            .iter()
            .map(|v| variant_keys(self.new, v, discriminator(p.nv)))
            .collect();

        let mut old_left: Vec<usize> = (0..a.len()).collect();
        let mut new_left: Vec<usize> = (0..b.len()).collect();
        let mut pairs: Vec<(usize, usize)> = vec![];

        // variants are matched by identity, never by position: first by `$ref` or identical
        // content, then by an unambiguous title, discriminator value or type
        for stage in 0..VARIANT_STAGES {
            for j in new_left.clone() {
                let Some(id) = new_keys[j][stage].as_ref() else {
                    continue;
                };
                let olds: Vec<usize> = old_left
                    .iter()
                    .copied()
                    .filter(|&i| old_keys[i][stage].as_ref() == Some(id))
                    .collect();
                let news = new_left
                    .iter()
                    .filter(|&&k| new_keys[k][stage].as_ref() == Some(id))
                    .count();
                let Some(&i) = olds.first() else {
                    continue;
                };
                if stage > 0 && (olds.len() != 1 || news != 1) {
                    continue;
                }
                pairs.push((i, j));
                old_left.retain(|&x| x != i);
                new_left.retain(|&x| x != j);
            }
        }

        for (i, j) in pairs {
            self.schema(
                &a[i],
                &format!("{ap}/{i}"),
                &b[j],
                &format!("{bp}/{j}"),
                dir,
            );
        }
        for &j in &new_left {
            self.report(
                dir.loosen(),
                format!("added {key} variant to {dir} schema at {np}"),
                &[format!("{bp}/{j}")],
            );
        }
        for &i in &old_left {
            self.report(
                dir.tighten(),
                format!("removed {key} variant from {dir} schema at {np}"),
                &[format!("{ap}/{i}")],
            );
        }
        if a.len() != b.len() {
            // positions shifted; the reported additions/removals explain the array change
            self.cover(&[ap, bp]);
        }
    }
}

/// Two schema views being compared.
struct Pair<'v, 'a> {
    ov: &'v View<'a>,
    op: &'v str,
    nv: &'v View<'a>,
    np: &'v str,
    dir: Direction,
}

impl Pair<'_, '_> {
    fn covers(&self, keys: &[&str]) -> Vec<String> {
        keys.iter()
            .flat_map(|k| [self.ov.ptr(self.op, k), self.nv.ptr(self.np, k)])
            .collect()
    }
}

/// Schema flattened with its `allOf` members, as seen in one direction.
#[derive(Default)]
struct View<'a> {
    keywords: BTreeMap<String, (&'a Value, String)>,
    properties: BTreeMap<String, (&'a Value, String)>,
    required: BTreeSet<String>,
    required_ptrs: Vec<String>,
}

impl<'a> View<'a> {
    fn build(root: &'a Value, node: &'a Value, ptr: &str, dir: Direction) -> Self {
        let mut view = View::default();
        view.collect(root, node, ptr, 0);

        // readOnly properties do not exist in requests, writeOnly ones in responses
        let hidden_flag = match dir {
            Direction::Request => "readOnly",
            Direction::Response => "writeOnly",
        };
        let hidden: Vec<String> = view
            .properties
            .iter()
            .filter(|(_, (schema, ptr))| {
                let (schema, _) = resolve(root, schema, ptr);
                schema.get(hidden_flag).and_then(Value::as_bool) == Some(true)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in hidden {
            view.properties.remove(&name);
            view.required.remove(&name);
        }

        view
    }

    fn collect(&mut self, root: &'a Value, node: &'a Value, ptr: &str, depth: usize) {
        if depth > 16 {
            return;
        }
        let (node, ptr) = resolve(root, node, ptr);
        let Some(obj) = node.as_object() else {
            return;
        };

        for (key, value) in obj {
            match key.as_str() {
                "$ref" | "allOf" => {}
                "properties" => {
                    if let Some(props) = value.as_object() {
                        let base = child(&ptr, "properties");
                        for (name, schema) in props {
                            self.properties
                                .entry(name.clone())
                                .or_insert_with(|| (schema, child(&base, name)));
                        }
                    }
                }
                "required" => {
                    if let Some(list) = value.as_array() {
                        self.required
                            .extend(list.iter().filter_map(Value::as_str).map(String::from));
                        self.required_ptrs.push(child(&ptr, "required"));
                    }
                }
                _ => {
                    self.keywords
                        .entry(key.clone())
                        .or_insert_with(|| (value, child(&ptr, key)));
                }
            }
        }

        if let Some(members) = obj.get("allOf").and_then(Value::as_array) {
            for (i, member) in members.iter().enumerate() {
                self.collect(root, member, &format!("{ptr}/allOf/{i}"), depth + 1);
            }
        }
    }

    fn get(&self, key: &str) -> Option<&'a Value> {
        self.keywords.get(key).map(|(v, _)| *v)
    }

    fn ptr(&self, schema_ptr: &str, key: &str) -> String {
        self.keywords
            .get(key)
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| child(schema_ptr, key))
    }
}

enum Additional<'a> {
    Open,
    Schema(&'a Value, String),
    Closed,
}

impl Additional<'_> {
    /// Openness ordering: lower rank accepts fewer objects.
    fn rank(&self) -> u8 {
        match self {
            Additional::Closed => 0,
            Additional::Schema(..) => 1,
            Additional::Open => 2,
        }
    }

    fn describe(&self) -> &'static str {
        match self {
            Additional::Closed => "false",
            Additional::Schema(..) => "schema",
            Additional::Open => "true",
        }
    }
}

fn additional<'a>(view: &View<'a>) -> Additional<'a> {
    match view.keywords.get("additionalProperties") {
        Some((Value::Bool(false), _)) => Additional::Closed,
        Some((value, ptr)) if value.is_object() => Additional::Schema(value, ptr.clone()),
        _ if view.get("unevaluatedProperties") == Some(&Value::Bool(false)) => Additional::Closed,
        _ => Additional::Open,
    }
}

type Requirement = BTreeMap<String, BTreeSet<String>>;

fn effective_security(root: &Value, side: &Side) -> (BTreeSet<Requirement>, String) {
    let (value, ptr) = match side.op.get("security") {
        Some(v) => (Some(v), child(&side.op_ptr, "security")),
        None => (root.get("security"), "/security".to_string()),
    };

    let reqs = value
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_object)
                .map(|req| {
                    req.iter()
                        .map(|(name, scopes)| {
                            let scopes = scopes
                                .as_array()
                                .map(|s| {
                                    s.iter()
                                        .filter_map(Value::as_str)
                                        .map(String::from)
                                        .collect()
                                })
                                .unwrap_or_default();
                            (name.clone(), scopes)
                        })
                        .collect()
                })
                .collect()
        })
        .unwrap_or_default();

    (reqs, ptr)
}

fn format_requirement(req: &Requirement) -> String {
    req.iter()
        .map(|(name, scopes)| {
            if scopes.is_empty() {
                format!("'{name}'")
            } else {
                format!(
                    "'{name}' [{}]",
                    scopes.iter().cloned().collect::<Vec<_>>().join(", ")
                )
            }
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

fn normalize_security_scheme(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(k, _)| k.as_str() != "description")
                .map(|(k, v)| {
                    let v = match (k.as_str(), v) {
                        // scope descriptions are documentation only
                        ("scopes", Value::Object(scopes)) => {
                            Value::Object(scopes.keys().map(|s| (s.clone(), Value::Null)).collect())
                        }
                        _ => normalize_security_scheme(v),
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn path_map(root: &Value) -> BTreeMap<String, PathEntry<'_>> {
    let mut out = BTreeMap::new();
    let Some(paths) = root.get("paths").and_then(Value::as_object) else {
        return out;
    };

    for (raw, item) in paths {
        let raw_ptr = child("/paths", raw);
        let (item, ptr) = resolve(root, item, &raw_ptr);
        out.entry(normalize_path(raw)).or_insert(PathEntry {
            raw,
            raw_ptr,
            ptr,
            item,
        });
    }

    out
}

/// `/users/{id}` and `/users/{userId}` describe the same endpoint.
fn normalize_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut in_param = false;
    for c in path.chars() {
        match c {
            '{' => {
                in_param = true;
                out.push_str("{}");
            }
            '}' => in_param = false,
            _ if in_param => {}
            _ => out.push(c),
        }
    }
    out
}

fn path_param_position(path: &str, name: &str) -> Option<usize> {
    path.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(param, _)| param))
        .position(|param| param == name)
}

fn methods(item: &Value) -> Vec<&'static str> {
    METHODS
        .into_iter()
        .filter(|m| item.get(m).is_some_and(Value::is_object))
        .collect()
}

fn params<'a>(root: &'a Value, side: &Side<'a>) -> BTreeMap<(String, String), Param<'a>> {
    let mut out = BTreeMap::new();

    // operation parameters override path item parameters
    for (container, container_ptr) in [
        (side.item, side.item_ptr.as_str()),
        (side.op, side.op_ptr.as_str()),
    ] {
        let Some(list) = container.get("parameters").and_then(Value::as_array) else {
            continue;
        };

        for (i, param) in list.iter().enumerate() {
            let (param, ptr) = resolve(root, param, &format!("{container_ptr}/parameters/{i}"));
            let (Some(name), Some(location)) = (
                param.get("name").and_then(Value::as_str),
                param.get("in").and_then(Value::as_str),
            ) else {
                continue;
            };

            let id = match location {
                // path parameters are matched by position, so renaming them is not breaking
                "path" => path_param_position(side.path, name)
                    .map(|i| format!("#{i}"))
                    .unwrap_or_else(|| name.to_string()),
                "header" => name.to_ascii_lowercase(),
                _ => name.to_string(),
            };

            out.insert(
                (location.to_string(), id),
                Param {
                    value: param,
                    ptr,
                    name: name.to_string(),
                    location: location.to_string(),
                },
            );
        }
    }

    out
}

fn param_required(param: &Param) -> bool {
    param.location == "path"
        || param
            .value
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

/// Effective `(style, explode)` of a parameter, defaults applied.
fn param_style(param: &Param) -> (String, bool) {
    let style = param
        .value
        .get("style")
        .and_then(Value::as_str)
        .unwrap_or(match param.location.as_str() {
            "path" | "header" => "simple",
            _ => "form",
        })
        .to_string();
    let explode = param
        .value
        .get("explode")
        .and_then(Value::as_bool)
        .unwrap_or(style == "form");
    (style, explode)
}

fn lowercase_map(value: Option<&Value>) -> BTreeMap<String, (&str, &Value)> {
    value
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), (k.as_str(), v)))
                .collect()
        })
        .unwrap_or_default()
}

fn normalize_servers(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .map(|servers| {
            servers
                .iter()
                .map(|server| {
                    let mut out = Map::new();
                    if let Some(url) = server.get("url") {
                        out.insert("url".to_string(), url.clone());
                    }
                    if let Some(vars) = server.get("variables").and_then(Value::as_object) {
                        let vars = vars
                            .iter()
                            .map(|(name, var)| {
                                let kept = ["default", "enum"]
                                    .into_iter()
                                    .filter_map(|k| var.get(k).map(|v| (k.to_string(), v.clone())))
                                    .collect();
                                (name.clone(), Value::Object(kept))
                            })
                            .collect();
                        out.insert("variables".to_string(), Value::Object(vars));
                    }
                    Value::Object(out)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn type_set(view: &View) -> Option<BTreeSet<String>> {
    let mut set: BTreeSet<String> = match view.get("type")? {
        Value::String(s) => BTreeSet::from([s.clone()]),
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
        _ => return None,
    };
    if view.get("nullable").and_then(Value::as_bool) == Some(true) {
        set.insert("null".to_string());
    }
    Some(set)
}

fn enum_values<'a>(view: &View<'a>) -> Option<Vec<&'a Value>> {
    if let Some(Value::Array(values)) = view.get("enum") {
        return Some(values.iter().collect());
    }
    view.get("const").map(|c| vec![c])
}

const VARIANT_STAGES: usize = 4;

/// Identities of a composition variant, from the strongest:
/// `$ref` or full content, title, discriminator value, type.
fn variant_keys(
    root: &Value,
    variant: &Value,
    discriminator: Option<&str>,
) -> [Option<String>; VARIANT_STAGES] {
    let exact = variant
        .get("$ref")
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or_else(|| variant.to_string());
    let (resolved, _) = resolve(root, variant, "");

    let title = resolved
        .get("title")
        .and_then(Value::as_str)
        .map(|t| format!("title:{t}"));

    let discriminator_value = discriminator.and_then(|name| {
        let property = resolved.get("properties")?.get(name)?;
        let (property, _) = resolve(root, property, "");
        let value = match (property.get("const"), property.get("enum")) {
            (Some(c), _) => c,
            (None, Some(Value::Array(values))) if values.len() == 1 => &values[0],
            _ => return None,
        };
        Some(format!("discriminator:{value}"))
    });

    let kind = resolved.get("type").map(|t| format!("type:{t}"));

    [Some(exact), title, discriminator_value, kind]
}

/// Follows local `$ref` chains. Returns the target node and its JSON pointer.
/// External or broken references are returned unresolved.
fn resolve<'a>(root: &'a Value, node: &'a Value, ptr: &str) -> (&'a Value, String) {
    let mut node = node;
    let mut ptr = ptr.to_string();

    for _ in 0..32 {
        let Some(reference) = node.get("$ref").and_then(Value::as_str) else {
            break;
        };
        let Some(fragment) = reference.strip_prefix('#') else {
            break;
        };
        let Some(target) = root.pointer(fragment) else {
            break;
        };
        node = target;
        ptr = fragment.to_string();
    }

    (node, ptr)
}

/// Structural diff of everything not explained semantically; each entry becomes a PATCH change.
fn generic_diff(old: &Value, new: &Value, ptr: &str, key: &str, out: &mut Vec<(String, String)>) {
    if old == new {
        return;
    }

    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in a {
                let p = child(ptr, k);
                match b.get(k) {
                    Some(w) => generic_diff(v, w, &p, k, out),
                    None => out.push((format!("removed {p}"), p)),
                }
            }
            for k in b.keys().filter(|k| !a.contains_key(*k)) {
                let p = child(ptr, k);
                out.push((format!("added {p}"), p));
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            // order is meaningful only for tuples
            if key != "prefixItems" && same_elements(a, b) {
                return;
            }
            if a.len() == b.len() {
                for (i, (v, w)) in a.iter().zip(b).enumerate() {
                    generic_diff(v, w, &format!("{ptr}/{i}"), "", out);
                }
            } else {
                out.push((format!("changed {ptr}"), ptr.to_string()));
            }
        }
        _ => out.push((format!("changed {ptr}"), ptr.to_string())),
    }
}

fn same_elements(a: &[Value], b: &[Value]) -> bool {
    let count = |list: &[Value], x: &Value| list.iter().filter(|y| *y == x).count();
    a.len() == b.len() && a.iter().all(|x| count(a, x) == count(b, x))
}

fn set_eq(a: &[Value], b: &[Value]) -> bool {
    a.iter().all(|x| b.contains(x)) && b.iter().all(|x| a.contains(x))
}

fn is_within(ptr: &str, prefix: &str) -> bool {
    ptr.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn child(ptr: &str, key: &str) -> String {
    format!("{ptr}/{}", key.replace('~', "~0").replace('/', "~1"))
}

fn show(value: Option<&Value>) -> String {
    match value {
        None => "none".to_string(),
        Some(Value::String(s)) => format!("'{s}'"),
        Some(v) => v.to_string(),
    }
}

fn format_set(set: &BTreeSet<String>) -> String {
    set.iter().cloned().collect::<Vec<_>>().join("|")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(paths: Value) -> Value {
        spec_with(paths, json!({}))
    }

    fn spec_with(paths: Value, components: Value) -> Value {
        json!({
            "openapi": "3.0.3",
            "info": {"title": "Test", "version": "1.0.0"},
            "paths": paths,
            "components": components,
        })
    }

    fn response(schema: Value) -> Value {
        json!({"/users": {"get": {"responses": {"200": {
            "description": "ok",
            "content": {"application/json": {"schema": schema}}
        }}}}})
    }

    fn request(schema: Value) -> Value {
        json!({"/users": {"post": {
            "requestBody": {"content": {"application/json": {"schema": schema}}},
            "responses": {"201": {"description": "created"}}
        }}})
    }

    fn level(old: &Value, new: &Value) -> Option<Level> {
        diff(old, new).unwrap().into_iter().map(|c| c.level).max()
    }

    fn both(old: Value, new: Value) -> (Option<Level>, Option<Level>) {
        (
            level(&spec(request(old.clone())), &spec(request(new.clone()))),
            level(&spec(response(old)), &spec(response(new))),
        )
    }

    fn object(props: Value, required: Value) -> Value {
        json!({"type": "object", "properties": props, "required": required})
    }

    #[test]
    fn test_identical_documents_have_no_changes() {
        let s = spec(response(json!({"type": "string"})));
        assert!(diff(&s, &s).unwrap().is_empty());
    }

    #[test]
    fn test_version_and_changelog_are_ignored() {
        let old = spec(response(json!({"type": "string"})));
        let mut new = old.clone();
        new["info"]["version"] = json!("2.0.0");
        new["info"]["x-version-changelog"] = json!(["[MAJOR] something"]);
        assert!(diff(&old, &new).unwrap().is_empty());
    }

    #[test]
    fn test_swagger_is_not_supported() {
        let old = json!({"swagger": "2.0", "info": {"version": "1.0.0"}, "paths": {}});
        assert!(matches!(
            diff(&old, &old),
            Err(Error::UnsupportedOpenapiVersion(_))
        ));
    }

    #[test]
    fn test_added_endpoint_is_minor() {
        let old = spec(json!({}));
        let new = spec(response(json!({"type": "string"})));
        let changes = diff(&old, &new).unwrap();
        assert_eq!(changes[0].to_string(), "[MINOR] added endpoint GET /users");
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn test_removed_endpoint_is_major() {
        let old = spec(response(json!({"type": "string"})));
        let new = spec(json!({}));
        let changes = diff(&old, &new).unwrap();
        assert_eq!(
            changes[0].to_string(),
            "[MAJOR] removed endpoint GET /users"
        );
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn test_removed_method_is_major() {
        let mut old = spec(response(json!({"type": "string"})));
        old["paths"]["/users"]["delete"] = json!({"responses": {"204": {"description": "ok"}}});
        let new = spec(response(json!({"type": "string"})));
        assert_eq!(level(&old, &new), Some(Level::Major));
    }

    #[test]
    fn test_renamed_path_parameter_is_patch() {
        let make = |name: &str| {
            spec(json!({format!("/users/{{{name}}}"): {"get": {
                "parameters": [{"name": name, "in": "path", "required": true, "schema": {"type": "string"}}],
                "responses": {"200": {"description": "ok"}}
            }}}))
        };
        let mut renamed = make("userId");
        renamed["paths"]["/users/{userId}"]["get"]["description"] = json!("docs");
        let changes = diff(&make("id"), &renamed).unwrap();
        assert!(changes
            .iter()
            .any(|c| c.message == "added /paths/~1users~1{userId}/get/description"));
        assert!(
            changes.iter().all(|c| c.level == Level::Patch),
            "{changes:?}"
        );
        assert!(changes
            .iter()
            .any(|c| c.message == "renamed path parameters in /users/{id} to /users/{userId}"));
    }

    fn with_params(params: Value) -> Value {
        spec(json!({"/users": {"get": {
            "parameters": params,
            "responses": {"200": {"description": "ok"}}
        }}}))
    }

    #[test]
    fn test_added_parameters() {
        let old = with_params(json!([]));
        let required = with_params(json!([{"name": "q", "in": "query", "required": true}]));
        let optional = with_params(json!([{"name": "q", "in": "query"}]));
        assert_eq!(level(&old, &required), Some(Level::Major));
        assert_eq!(level(&old, &optional), Some(Level::Minor));
        assert_eq!(level(&optional, &old), Some(Level::Major));
    }

    #[test]
    fn test_parameter_required_changes() {
        let optional = with_params(json!([{"name": "q", "in": "query"}]));
        let required = with_params(json!([{"name": "q", "in": "query", "required": true}]));
        assert_eq!(level(&optional, &required), Some(Level::Major));
        assert_eq!(level(&required, &optional), Some(Level::Minor));
    }

    #[test]
    fn test_parameter_location_change_is_major() {
        let query = with_params(json!([{"name": "q", "in": "query"}]));
        let header = with_params(json!([{"name": "q", "in": "header"}]));
        assert_eq!(level(&query, &header), Some(Level::Major));
    }

    #[test]
    fn test_operation_overrides_path_item_parameter() {
        let old = spec(json!({"/users": {
            "parameters": [{"name": "q", "in": "query"}],
            "get": {"responses": {"200": {"description": "ok"}}}
        }}));
        let new = spec(json!({"/users": {
            "parameters": [{"name": "q", "in": "query"}],
            "get": {
                "parameters": [{"name": "q", "in": "query", "required": true}],
                "responses": {"200": {"description": "ok"}}
            }
        }}));
        assert_eq!(level(&old, &new), Some(Level::Major));
    }

    #[test]
    fn test_parameter_schema_is_compared_as_request() {
        let old = with_params(
            json!([{"name": "q", "in": "query", "schema": {"type": "string", "enum": ["a"]}}]),
        );
        let new = with_params(
            json!([{"name": "q", "in": "query", "schema": {"type": "string", "enum": ["a", "b"]}}]),
        );
        assert_eq!(level(&old, &new), Some(Level::Minor));
        assert_eq!(level(&new, &old), Some(Level::Major));
    }

    #[test]
    fn test_added_optional_property_is_minor() {
        let old = object(json!({"a": {"type": "string"}}), json!([]));
        let new = object(
            json!({"a": {"type": "string"}, "b": {"type": "string"}}),
            json!([]),
        );
        assert_eq!(both(old, new), (Some(Level::Minor), Some(Level::Minor)));
    }

    #[test]
    fn test_added_property_to_closed_object() {
        let mut old = object(json!({"a": {"type": "string"}}), json!([]));
        old["additionalProperties"] = json!(false);
        let mut new = object(
            json!({"a": {"type": "string"}, "b": {"type": "string"}}),
            json!([]),
        );
        new["additionalProperties"] = json!(false);
        assert_eq!(both(old, new), (Some(Level::Minor), Some(Level::Major)));
    }

    #[test]
    fn test_unevaluated_properties_closes_object() {
        let mut old = object(json!({"a": {"type": "string"}}), json!([]));
        old["unevaluatedProperties"] = json!(false);
        let mut new = object(
            json!({"a": {"type": "string"}, "b": {"type": "string"}}),
            json!([]),
        );
        new["unevaluatedProperties"] = json!(false);
        assert_eq!(both(old, new).1, Some(Level::Major));
    }

    #[test]
    fn test_closing_object() {
        let open = object(json!({"a": {"type": "string"}}), json!([]));
        let mut closed = open.clone();
        closed["additionalProperties"] = json!(false);
        assert_eq!(
            both(open.clone(), closed.clone()),
            (Some(Level::Major), Some(Level::Minor))
        );
        assert_eq!(both(closed, open), (Some(Level::Minor), Some(Level::Major)));
    }

    #[test]
    fn test_removed_property_is_major() {
        let old = object(
            json!({"a": {"type": "string"}, "b": {"type": "string"}}),
            json!([]),
        );
        let new = object(json!({"a": {"type": "string"}}), json!([]));
        assert_eq!(both(old, new), (Some(Level::Major), Some(Level::Major)));
    }

    #[test]
    fn test_renamed_property_is_major() {
        let old = object(json!({"name": {"type": "string"}}), json!([]));
        let new = object(json!({"fullName": {"type": "string"}}), json!([]));
        assert_eq!(both(old, new), (Some(Level::Major), Some(Level::Major)));
    }

    #[test]
    fn test_added_required_property() {
        let old = object(json!({"a": {"type": "string"}}), json!(["a"]));
        let new = object(
            json!({"a": {"type": "string"}, "b": {"type": "string"}}),
            json!(["a", "b"]),
        );
        assert_eq!(both(old, new), (Some(Level::Major), Some(Level::Minor)));
    }

    #[test]
    fn test_required_flag_changes() {
        let optional = object(json!({"a": {"type": "string"}}), json!([]));
        let required = object(json!({"a": {"type": "string"}}), json!(["a"]));
        assert_eq!(
            both(optional.clone(), required.clone()),
            (Some(Level::Major), Some(Level::Minor))
        );
        assert_eq!(
            both(required, optional),
            (Some(Level::Minor), Some(Level::Major))
        );
    }

    #[test]
    fn test_changed_type_is_major() {
        let old = object(json!({"a": {"type": "string"}}), json!([]));
        let new = object(json!({"a": {"type": "integer"}}), json!([]));
        assert_eq!(both(old, new), (Some(Level::Major), Some(Level::Major)));
    }

    #[test]
    fn test_changed_format_is_major() {
        let base = json!({"type": "string", "format": "date"});
        let mut format = base.clone();
        format["format"] = json!("date-time");
        assert_eq!(both(base, format), (Some(Level::Major), Some(Level::Major)));
    }

    #[test]
    fn test_nullable_changes() {
        let plain = json!({"type": "string"});
        let nullable = json!({"type": "string", "nullable": true});
        let nullable_31 = json!({"type": ["string", "null"]});
        assert_eq!(
            both(plain.clone(), nullable),
            (Some(Level::Minor), Some(Level::Major))
        );
        assert_eq!(
            both(nullable_31, plain),
            (Some(Level::Major), Some(Level::Minor))
        );
    }

    #[test]
    fn test_enum_changes() {
        let small = json!({"type": "string", "enum": ["a"]});
        let large = json!({"type": "string", "enum": ["a", "b"]});
        assert_eq!(
            both(small.clone(), large.clone()),
            (Some(Level::Minor), Some(Level::Major))
        );
        assert_eq!(both(large, small), (Some(Level::Major), Some(Level::Minor)));
    }

    #[test]
    fn test_enum_order_is_ignored() {
        let a = json!({"type": "string", "enum": ["a", "b"]});
        let b = json!({"type": "string", "enum": ["b", "a"]});
        assert_eq!(both(a, b), (None, None));
    }

    #[test]
    fn test_constraint_changes() {
        let loose = json!({"type": "string", "maxLength": 20, "minLength": 1});
        let strict = json!({"type": "string", "maxLength": 10, "minLength": 2});
        assert_eq!(
            both(loose.clone(), strict.clone()),
            (Some(Level::Major), Some(Level::Minor))
        );
        assert_eq!(
            both(strict, loose),
            (Some(Level::Minor), Some(Level::Major))
        );
    }

    #[test]
    fn test_one_of_variants() {
        let one = json!({"oneOf": [{"type": "string"}]});
        let two = json!({"oneOf": [{"type": "string"}, {"type": "integer"}]});
        assert_eq!(
            both(one.clone(), two.clone()),
            (Some(Level::Minor), Some(Level::Major))
        );
        assert_eq!(both(two, one), (Some(Level::Major), Some(Level::Minor)));
    }

    #[test]
    fn test_pattern_changes() {
        let plain = json!({"type": "string"});
        let a = json!({"type": "string", "pattern": "^a"});
        let b = json!({"type": "string", "pattern": "^b"});
        assert_eq!(
            both(plain.clone(), a.clone()),
            (Some(Level::Major), Some(Level::Minor))
        );
        assert_eq!(
            both(a.clone(), plain),
            (Some(Level::Minor), Some(Level::Major))
        );
        assert_eq!(both(a, b), (Some(Level::Minor), Some(Level::Minor)));
    }

    #[test]
    fn test_variant_inserted_in_the_middle() {
        let old = json!({"oneOf": [{"type": "string"}, {"type": "integer"}]});
        let new = json!({"oneOf": [{"type": "string"}, {"type": "boolean"}, {"type": "integer"}]});
        let changes = diff(&spec(request(old)), &spec(request(new))).unwrap();
        assert_eq!(
            changes.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec!["[MINOR] added oneOf variant to request schema at /paths/~1users/post/requestBody/content/application~1json/schema"]
        );
    }

    #[test]
    fn test_modified_variant_is_matched_by_title() {
        let variant =
            |props: Value| json!({"title": "Card", "type": "object", "properties": props});
        let old = json!({"oneOf": [{"type": "string"}, variant(json!({"a": {"type": "string"}}))]});
        let new = json!({"oneOf": [
            variant(json!({"a": {"type": "string"}, "b": {"type": "string"}})),
            {"type": "string"}
        ]});
        assert_eq!(both(old, new), (Some(Level::Minor), Some(Level::Minor)));
    }

    #[test]
    fn test_modified_variant_is_matched_by_discriminator() {
        let variant = |kind: &str, extra: Value| {
            let mut props = json!({"kind": {"type": "string", "enum": [kind]}});
            if let (Some(p), Some(e)) = (props.as_object_mut(), extra.as_object()) {
                p.extend(e.clone());
            }
            json!({"type": "object", "properties": props})
        };
        let make = |card: Value| {
            json!({
                "discriminator": {"propertyName": "kind"},
                "oneOf": [variant("cash", json!({})), card]
            })
        };
        let old = make(variant("card", json!({})));
        let new = make(variant("card", json!({"number": {"type": "string"}})));
        assert_eq!(both(old, new), (Some(Level::Minor), Some(Level::Minor)));
    }

    #[test]
    fn test_replaced_variant_is_breaking_in_both_directions() {
        let old = json!({"oneOf": [{"type": "string"}, {"type": "integer"}]});
        let new = json!({"oneOf": [{"type": "string"}, {"type": "boolean"}]});
        assert_eq!(both(old, new), (Some(Level::Major), Some(Level::Major)));
    }

    #[test]
    fn test_nested_array_property() {
        let old = object(
            json!({"items": {"type": "array", "items": object(json!({"a": {"type": "string"}}), json!([]))}}),
            json!([]),
        );
        let new = object(
            json!({"items": {"type": "array", "items": object(json!({}), json!([]))}}),
            json!([]),
        );
        assert_eq!(both(old, new), (Some(Level::Major), Some(Level::Major)));
    }

    #[test]
    fn test_all_of_is_flattened() {
        let old = json!({"allOf": [
            {"type": "object", "properties": {"a": {"type": "string"}}},
            {"properties": {"b": {"type": "string"}}}
        ]});
        let new = json!({"allOf": [
            {"type": "object", "properties": {"a": {"type": "string"}}},
            {"properties": {"b": {"type": "integer"}}}
        ]});
        assert_eq!(both(old, new), (Some(Level::Major), Some(Level::Major)));
    }

    #[test]
    fn test_read_only_property_is_ignored_in_request() {
        let old = object(
            json!({"id": {"type": "string", "readOnly": true}}),
            json!([]),
        );
        let new = object(json!({}), json!([]));
        let req_old = spec(request(old.clone()));
        let req_new = spec(request(new.clone()));
        assert_eq!(level(&req_old, &req_new), Some(Level::Patch));
        assert_eq!(
            level(&spec(response(old)), &spec(response(new))),
            Some(Level::Major)
        );
    }

    #[test]
    fn test_change_in_referenced_component_is_detected() {
        let paths = response(json!({"$ref": "#/components/schemas/User"}));
        let old = spec_with(
            paths.clone(),
            json!({"schemas": {"User": object(json!({"email": {"type": "string"}}), json!([]))}}),
        );
        let new = spec_with(
            paths,
            json!({"schemas": {"User": object(json!({}), json!([]))}}),
        );
        let changes = diff(&old, &new).unwrap();
        assert_eq!(
            changes.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec![
                "[MAJOR] removed property 'email' from response schema at /components/schemas/User"
            ]
        );
    }

    #[test]
    fn test_recursive_schema_terminates() {
        let node = |extra: Value| {
            let mut props = json!({
                "children": {"type": "array", "items": {"$ref": "#/components/schemas/Node"}}
            });
            if let (Some(p), Some(e)) = (props.as_object_mut(), extra.as_object()) {
                p.extend(e.clone());
            }
            json!({"schemas": {"Node": {"type": "object", "properties": props}}})
        };
        let paths = response(json!({"$ref": "#/components/schemas/Node"}));
        let old = spec_with(paths.clone(), node(json!({})));
        let new = spec_with(paths, node(json!({"name": {"type": "string"}})));
        assert_eq!(level(&old, &new), Some(Level::Minor));
    }

    #[test]
    fn test_response_status_codes() {
        let old = spec(response(json!({"type": "string"})));
        let mut new = old.clone();
        new["paths"]["/users"]["get"]["responses"]["404"] = json!({"description": "not found"});
        assert_eq!(level(&old, &new), Some(Level::Minor));
        assert_eq!(level(&new, &old), Some(Level::Major));
    }

    #[test]
    fn test_media_types() {
        let old = spec(response(json!({"type": "string"})));
        let mut new = old.clone();
        new["paths"]["/users"]["get"]["responses"]["200"]["content"]["application/xml"] =
            json!({"schema": {"type": "string"}});
        assert_eq!(level(&old, &new), Some(Level::Minor));
        assert_eq!(level(&new, &old), Some(Level::Major));
    }

    #[test]
    fn test_request_body_required() {
        let mut old = spec(request(json!({"type": "string"})));
        let mut new = old.clone();
        old["paths"]["/users"]["post"]["requestBody"]["required"] = json!(false);
        new["paths"]["/users"]["post"]["requestBody"]["required"] = json!(true);
        assert_eq!(level(&old, &new), Some(Level::Major));
        assert_eq!(level(&new, &old), Some(Level::Minor));
    }

    #[test]
    fn test_introduced_authentication_is_major() {
        let old = spec(response(json!({"type": "string"})));
        let mut new = old.clone();
        new["security"] = json!([{"bearer": []}]);
        new["components"]["securitySchemes"] =
            json!({"bearer": {"type": "http", "scheme": "bearer"}});
        assert_eq!(level(&old, &new), Some(Level::Major));
        assert_eq!(level(&new, &old), Some(Level::Major));
    }

    #[test]
    fn test_alternative_authentication_is_minor() {
        let mut old = spec(response(json!({"type": "string"})));
        old["security"] = json!([{"bearer": []}]);
        let mut new = old.clone();
        new["security"] = json!([{"bearer": []}, {"apiKey": []}]);
        assert_eq!(level(&old, &new), Some(Level::Minor));
    }

    #[test]
    fn test_changed_servers_are_minor() {
        let mut old = spec(json!({}));
        old["servers"] = json!([{"url": "https://a.example.com"}]);
        let mut new = old.clone();
        new["servers"] = json!([{"url": "https://b.example.com"}]);
        assert_eq!(level(&old, &new), Some(Level::Minor));
    }

    #[test]
    fn test_documentation_changes_are_patch() {
        let old = spec(response(json!({"type": "string"})));

        let mut operation_id = old.clone();
        operation_id["paths"]["/users"]["get"]["operationId"] = json!("listUsers");
        let mut description = old.clone();
        description["paths"]["/users"]["get"]["responses"]["200"]["description"] = json!("users");

        assert_eq!(level(&old, &operation_id), Some(Level::Patch));
        let changes = diff(&old, &description).unwrap();
        assert_eq!(
            changes.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec!["[PATCH] changed /paths/~1users/get/responses/200/description"]
        );
    }

    #[test]
    fn test_deprecation_is_minor() {
        let old = spec(response(json!({"type": "string"})));
        let mut new = old.clone();
        new["paths"]["/users"]["get"]["deprecated"] = json!(true);
        assert_eq!(level(&old, &new), Some(Level::Minor));
    }

    #[test]
    fn test_semantic_changes_hide_generic_entries() {
        let old = object(json!({"a": {"type": "string"}}), json!([]));
        let new = object(json!({"a": {"type": "integer"}}), json!([]));
        let changes = diff(&spec(response(old)), &spec(response(new))).unwrap();
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].level, Level::Major);
    }
}
