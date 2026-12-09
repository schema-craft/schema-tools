# OpenAPI version bumping

`schematools process bump-openapi` sets `info.version` of an OpenAPI specification by comparing it with its previous version.

```
schematools process bump-openapi <current-file> --original <previous-file> [--kind x-version|semantic] [--offline]
```

| Option | Description |
|--------|-------------|
| `<current-file>` | Specification to be versioned. Printed to stdout (or written with `--to-file`) with the new version. |
| `--original` | Previous, already released version of the specification. |
| `--kind` | `x-version` (default) or `semantic`. |
| `--offline` | `semantic` only: remote (`http`/`https`) references are not fetched. |

There are two modes:

- [`x-version`](#kind-x-version) — for specifications merged from several services; the version follows the versions of the merged parts.
- [`semantic`](#kind-semantic) — compares the structure of both specifications and bumps the version based on the detected changes.

## Kind `x-version`

Used together with `merge-openapi --add-version <label>`, which stores the version of each merged service in `info.x-version-<label>`.

Each `info.x-version-*` field in the original spec is compared component by component against the same field in the current spec:

- if any field has a higher major version → major bump,
- else if any field has a higher minor version → minor bump,
- else if any field has a higher patch version → patch bump,
- otherwise `info.version` from the original spec is kept.

The bump is applied to `info.version` from the original spec. All versions must be valid semver strings, and every `x-version-*` field from the original must exist in the current spec.

| original `info` | current `info` | result |
|-----------------|----------------|--------|
| `version: 0.0.8`, `x-version-a: 0.5.0` | `x-version-a: 1.0.0` | `1.0.0` |
| `version: 0.0.8`, `x-version-a: 0.5.0` | `x-version-a: 0.6.0` | `0.1.0` |
| `version: 0.0.8`, `x-version-a: 0.5.0` | `x-version-a: 0.5.1` | `0.0.9` |

## Kind `semantic`

```
schematools process bump-openapi openapi.yaml --original released/openapi.yaml --kind semantic
```

Only OpenAPI 3.0 and 3.1 are supported; other documents (e.g. Swagger 2.0) fail with an error.

The command:

1. compares both specifications and collects a list of changes, each classified as MAJOR, MINOR or PATCH,
2. if there are no changes at all, leaves `info.version` and `info.x-version-changelog` unchanged,
3. otherwise computes the new version from the most severe change and writes it to `info.version`,
4. writes the list of changes to `info.x-version-changelog` (replacing any previous list).

### Levels

| Level | Meaning | Examples |
|-------|---------|----------|
| **MAJOR** | A client written against the previous version may stop working. | removed endpoint, new required parameter, removed response property |
| **MINOR** | New, backward-compatible functionality. | new endpoint, new optional parameter, new status code |
| **PATCH** | Anything else that differs; the contract is unchanged. | descriptions, examples, `operationId`, tags |

### Request vs response

Whether a schema change is breaking depends on the direction of the data:

- **request** (parameters, request body) — the server may accept *more*, but not less. Old clients keep sending what they sent before.
- **response** (response body, response headers) — the server may guarantee *more*, but must not return anything an old client does not expect.

Because of this, most schema rules are mirrored between requests and responses:

| Change of the contract | Request | Response |
|------------------------|---------|----------|
| **tightening** — fewer values are valid (new constraint, removed enum value, field becomes required, ...) | MAJOR | MINOR |
| **loosening** — more values are valid (removed constraint, new enum value, field becomes optional, ...) | MINOR | MAJOR |

For example, adding an enum value is fine in a request (the server accepts one more value), but breaking in a response (an old client may not handle it).

## New version

### Base version

The new version is computed from the version of the **original** specification. If the original has no `info.version`, the version of the current specification is used. If neither has a version, the result is `0.1.0`.

### Bump

| Most severe change | Version `≥ 1.0.0` | Version `0.x` |
|--------------------|-------------------|---------------|
| MAJOR | `X.Y.Z` → `X+1.0.0` | `0.Y.Z` → `0.Y+1.0` |
| MINOR | `X.Y.Z` → `X.Y+1.0` | `0.Y.Z` → `0.Y+1.0` |
| PATCH | `X.Y.Z` → `X.Y.Z+1` | `0.Y.Z` → `0.Y.Z+1` |
| no changes | unchanged | unchanged |

Before `1.0.0`, breaking changes are allowed in minor releases, so MAJOR bumps the minor version there. Pre-release and build metadata (`-alpha.1`, `+build`) are dropped by a bump.

### Manually bumped versions

If the current specification already has a version greater than or equal to the computed one, it is kept; otherwise the computed version is written. This way the version is always bumped when needed, but never bumped twice.

| original | current | most severe change | result |
|----------|---------|--------------------|--------|
| `1.2.0` | `1.2.0` | MINOR | `1.3.0` |
| `1.2.0` | `1.3.0` | MAJOR | `2.0.0` (manual bump too small) |
| `1.2.0` | `2.0.0` | MINOR | `2.0.0` (manual bump kept) |
| `0.3.2` | `0.3.2` | MAJOR | `0.4.0` |
| — | `1.0.0` | PATCH | `1.0.1` |
| — | — | any | `0.1.0` |
| `1.2.0` | `1.2.0` | none | unchanged |

Invalid semver versions fail with an error.

## Changelog

Detected changes are written to `info.x-version-changelog` as a list of strings, sorted from MAJOR to PATCH and alphabetically within a level. Any previous list is replaced.

```yaml
info:
  title: Users
  version: 2.0.0
  x-version-changelog:
    - "[MAJOR] added enum value 'archived' to response schema at /components/schemas/User/properties/status"
    - "[MAJOR] added optional property 'email' to response schema at /components/schemas/User (additionalProperties: false)"
    - "[MAJOR] removed endpoint DELETE /users/{id}"
    - "[MINOR] added endpoint GET /users/{id}/history"
    - "[PATCH] added /paths/~1users~1{userId}/get/description"
    - "[PATCH] renamed path parameters in /users/{id} to /users/{userId}"
```

Locations are JSON pointers (`/` inside a key is written as `~1`). PATCH entries are not repeated for places already covered by a MAJOR or MINOR entry; for example, a changed `type` produces one MAJOR entry, not an extra PATCH entry for the same field.

## References (`$ref`)

- Local references (`#/components/...`) are followed during comparison, so a change in a component is detected in every endpoint that uses it. The changelog points to the component, e.g. `/components/schemas/User`.
- External references (other files, URLs) are resolved before comparison. The output keeps all references as they were.
- Recursive schemas (e.g. a tree node that contains its children) are supported.

With `--offline`, remote (`http`/`https`) references are not fetched and are compared as written: a changed URL is MAJOR, while a change in the content behind the same URL is not detected. Local files are still resolved. Without `--offline`, an unreachable URL fails with an error.

In `chain`, `--offline` applies to the whole chain for that file: its remote references are not fetched in any step.

```
schematools chain \
  -c "process bump-openapi openapi.yaml --original released.yaml --kind semantic --offline" \
  -c "output --to-file openapi.yaml"
```

## Rules

### Endpoints

Endpoints are matched by path and HTTP method. Path parameter names are ignored when matching, so `/users/{id}` and `/users/{userId}` are treated as the same endpoint.

| Change | Level |
|--------|-------|
| Endpoint (path + method) removed | MAJOR |
| Endpoint added | MINOR |
| Endpoint marked as `deprecated: true` (or deprecation removed) | MINOR |
| Path parameter renamed (`/users/{id}` → `/users/{userId}`) | PATCH |
| `servers` changed (root, path or operation level) | MINOR |
| Path without any operation added or removed | PATCH |

### Parameters

Parameters on the path item and the operation are merged; operation-level ones override path-level ones with the same name and location. A parameter is identified by its location (`in`) and name; header names are case-insensitive and path parameters are matched by position in the path. Changing a parameter's location counts as a removal plus an addition.

| Change | Level |
|--------|-------|
| Parameter removed | MAJOR |
| Required parameter added (path parameters are always required) | MAJOR |
| Optional parameter added | MINOR |
| Parameter became required | MAJOR |
| Parameter became optional | MINOR |
| Serialization changed (`style`, `explode`, defaults taken into account) | MAJOR |
| `schema` added or removed | MAJOR |
| `schema` changed | [schema rules](#schemas), request direction |

### Request body

| Change | Level |
|--------|-------|
| Request body removed | MAJOR |
| Required request body added | MAJOR |
| Optional request body added | MINOR |
| Request body became required | MAJOR |
| Request body became optional | MINOR |
| Media type (e.g. `application/json`) removed | MAJOR |
| Media type added | MINOR |
| Schema of a media type added / removed | MAJOR / MINOR |
| Schema changed | [schema rules](#schemas), request direction |

### Responses

Status codes are compared as written, including `default` and ranges such as `2XX`.

| Change | Level |
|--------|-------|
| Status code removed | MAJOR |
| Status code added | MINOR |
| Media type removed | MAJOR |
| Media type added | MINOR |
| Schema of a media type added / removed | MINOR / MAJOR |
| Schema changed | [schema rules](#schemas), response direction |
| Header removed | MAJOR |
| Header added | MINOR |
| Header became required / optional | MINOR / MAJOR |
| Header `schema` added or removed | MAJOR |
| Header `schema` changed | [schema rules](#schemas), response direction |

### Authentication

The security of an operation is its own `security`, or the root `security` when the operation has none. An operation allows anonymous access when its security is empty or contains an empty requirement `{}`.

| Change | Level |
|--------|-------|
| Authentication introduced where anonymous access was allowed | MAJOR |
| Authentication became optional | MINOR |
| Security requirement removed (others remain, anonymous access not allowed) | MAJOR |
| Security requirement removed, anonymous access allowed | MINOR |
| Alternative security requirement added | MINOR |
| Security scheme in `components.securitySchemes` removed | MAJOR |
| Security scheme changed (type, location, name, flows, scopes; descriptions are ignored) | MAJOR |
| Security scheme added | PATCH |

### Schemas

Schemas are compared recursively: properties, array `items`, `additionalProperties`, `oneOf`/`anyOf` variants, and so on. The level depends on the [direction](#request-vs-response).

#### Properties

| Change | Request | Response |
|--------|---------|----------|
| Property removed | MAJOR | MAJOR |
| Optional property added | MINOR | MINOR (MAJOR when `additionalProperties: false`) |
| Required property added | MAJOR | MINOR (MAJOR when `additionalProperties: false`) |
| Property became required | MAJOR | MINOR |
| Property became optional | MINOR | MAJOR |

Renaming a property is a removal plus an addition, so it is always MAJOR.

`readOnly` properties exist only in responses and `writeOnly` ones only in requests; in the other direction they are ignored. Marking a property as `readOnly` is therefore a removal from the request.

#### Closed objects (`additionalProperties: false`)

An object with `additionalProperties: false` (or `unevaluatedProperties: false` in OpenAPI 3.1) does not allow any properties other than the listed ones. A client validating such a response strictly would reject an unknown property, which is why adding any property to a closed **response** object is MAJOR. In a request, an old client simply does not send the new optional property, so it stays MINOR.

Changes to `additionalProperties` itself (missing means `true`):

| Change | Request | Response |
|--------|---------|----------|
| `true` → schema → `false` (more restrictive) | MAJOR | MINOR |
| `false` → schema → `true` (less restrictive) | MINOR | MAJOR |
| schema changed | schema rules | schema rules |

#### Types and values

| Change | Request | Response |
|--------|---------|----------|
| `type` changed (e.g. `string` → `integer`) | MAJOR | MAJOR |
| `type` added / removed | MAJOR / MINOR | MINOR / MAJOR |
| Became nullable (`nullable: true`, or `"null"` added to `type`) | MINOR | MAJOR |
| Became non-nullable | MAJOR | MINOR |
| `format` changed, added or removed | MAJOR | MAJOR |
| `multipleOf` or `not` changed | MAJOR | MAJOR |
| `discriminator.propertyName` changed | MAJOR | MAJOR |
| `default` changed | MAJOR | PATCH |
| Enum value added (`enum` or `const`) | MINOR | MAJOR |
| Enum value removed | MAJOR | MINOR |
| `enum` restriction added / removed | MAJOR / MINOR | MINOR / MAJOR |

The order of enum values does not matter.

#### Constraints

| Change | Request | Response |
|--------|---------|----------|
| Stricter limit: `maxLength`, `maxItems`, `maxProperties`, `maximum`, `exclusiveMaximum` lowered; `minLength`, `minItems`, `minProperties`, `minimum`, `exclusiveMinimum` raised; a limit added; `uniqueItems` enabled | MAJOR | MINOR |
| Looser limit (the opposite, or a limit removed) | MINOR | MAJOR |
| `pattern` added | MAJOR | MINOR |
| `pattern` removed | MINOR | MAJOR |
| `pattern` changed | MINOR | MINOR |

Regular expressions are not analyzed semantically, so a changed `pattern` is always reported as MINOR (assuming a format correction). If the new pattern rejects values that were accepted before, bump the major version manually.

#### Arrays

| Change | Request | Response |
|--------|---------|----------|
| `items` added / removed | MAJOR / MINOR | MINOR / MAJOR |
| `items` changed | schema rules | schema rules |
| `prefixItems` added, removed or changed in length | MAJOR | MAJOR |

#### Compositions

`allOf` members are merged into one schema before comparison, so moving a property between `allOf` members is not a change. If any member is closed (`additionalProperties: false`), the whole object is treated as closed.

`oneOf` / `anyOf` variants are matched by identity rather than position, so inserting a variant in the middle of the list is detected as an addition. Variants are matched in this order:

1. the same `$ref` or identical content,
2. the same `title`,
3. the same discriminator value (`enum` with one value or `const` on the `discriminator.propertyName` property),
4. the same `type`.

Steps 2–4 are used only when the match is unambiguous. Matched variants are compared with the schema rules.

| Change | Request | Response |
|--------|---------|----------|
| Variant added | MINOR | MAJOR |
| Variant removed | MAJOR | MINOR |
| Variant changed | schema rules | schema rules |
| `oneOf` / `anyOf` added to or removed from a schema | MAJOR | MAJOR |

A variant that cannot be matched counts as removed plus added, which is MAJOR in both directions. This happens, for example, when an inline variant without a `title` is changed alongside another variant of the same type.

### Everything else: PATCH

Any other difference between the documents is a PATCH change and appears in the changelog with its location, for example:

- descriptions, summaries, titles, examples,
- `operationId`, `tags`, `externalDocs`, `info.contact`, `info.license`,
- components that are not used by any endpoint,
- `webhooks`, `callbacks`, `links`, `discriminator.mapping` (these are not analyzed semantically, so a change in them is never MAJOR).

Not considered a change:

- `info.version` and `info.x-version-changelog`,
- the order of keys in objects,
- the order of items in lists (e.g. `enum`, `required`, `tags`, parameters), except `prefixItems`.
