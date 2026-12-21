# Model capability configuration

Model capabilities are metadata for the ordinary `GET /v1/models` response. They do not change routing, reject requests, or impose token limits. The Codex directory and its context overrides are separate.

## Admin API for external frontends

Call the gateway from the frontend's backend with `Authorization: Bearer <admin-key>`. Keep the administrator key out of browser code and URLs. The frontend does not need access to provider credentials or the full gateway configuration.

`GET /v1/model-capabilities` returns the configured entries, not the resolved model catalog:

```json
{
  "revision": "<opaque revision>",
  "writable": true,
  "data": {
    "team/model": {"context_window": 200000, "supports_vision": false}
  }
}
```

`PATCH /v1/model-capabilities` accepts the last revision returned by GET or PATCH, a public model ID, and the complete record for that model. It returns the same response shape as GET. Model IDs go in the JSON body, so IDs containing `/` do not require special URL encoding.

```json
{
  "revision": "<opaque revision>",
  "model": "team/model",
  "capabilities": {
    "context_window": 200000,
    "max_output_tokens": 8192,
    "supports_vision": false
  }
}
```

- Omit a field or set it to `null` to mark it unknown. Token counts must be positive integers, and `supports_vision` must be a boolean when set.
- Send `"capabilities": null` to delete the record. Updating one record leaves other models and preferences unchanged.
- A stale revision returns `409`; re-fetch before retrying. Invalid fields or values return `400`.
- Saves persist in local `api.yaml` or in the managed control plane. A standalone gateway using remote `CONFIG_URL` is read-only (`writable: false`; PATCH returns `409`). For local Docker writes, mount the configuration directory as writable rather than bind-mounting `api.yaml` as a single file: saves replace the file atomically. `writable` indicates the configuration mode, not filesystem permissions. If a write returns `503`, fetch the current configuration before retrying.

## Config and public model discovery

The same map can be configured under `preferences.model_capabilities` in the gateway configuration:

```yaml
preferences:
  model_capabilities:
    team/model:
      context_window: 200000
      max_output_tokens: 8192
      supports_vision: false
```

The ordinary `/v1/models` response adds `context_window`, `max_output_tokens`, and `supports_vision` to each visible `data[]` item. Matching uses the public model ID, first by exact match, then by the longest configured prefix followed by `-` (e.g. `team/model` can match `team/model-2026`). Matching is case-sensitive and selects one whole record: an exact record with missing fields does not inherit them from a prefix. Unknown values are returned as `null`, and the existing `gpt-6-astra` context-window metadata is unchanged.

All channels serving the same public ID share its advertised record. Only set capabilities that its available routes can honor.
