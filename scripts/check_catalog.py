"""Compare the bundled operation contract with a downloaded public OpenAPI document."""
import argparse
import json
import sys
from pathlib import Path

CATALOG = Path(__file__).resolve().parents[1] / "data" / "operations.json"
SCHEMAS = CATALOG.with_name("schemas.json")
METHODS = {"get", "post", "patch", "delete", "put", "head", "options", "trace"}


def body_schema(spec, schema):
    if "$ref" in schema:
        return spec["components"]["schemas"][schema["$ref"].split("/")[-1]]
    return schema


def field_names(spec, schema):
    schema = body_schema(spec, schema)
    names = set(schema.get("properties", {}))
    for group in ("anyOf", "oneOf", "allOf"):
        for variant in schema.get(group, []):
            names.update(field_names(spec, variant))
    return names


def parameters(rows):
    return sorted((r["in"], r["name"], r.get("required", False)) for r in rows)


def has_array(schema):
    return schema.get("type") == "array" or any(has_array(v) for v in schema.get("anyOf", []))


def compact_schema(value):
    """Keep validation keywords and actual property names, including a field named 'title'."""
    if isinstance(value, list):
        return [compact_schema(item) for item in value]
    if not isinstance(value, dict):
        return value
    result = {}
    for name, item in value.items():
        if name == "properties":
            result[name] = {key: compact_schema(prop) for key, prop in item.items()}
        elif name not in {"description", "title", "examples", "example"}:
            result[name] = compact_schema(item)
    return result


def public_schemas(spec, remote):
    operations = {}
    responses = {}
    for (method, path), op in remote.items():
        responses[f"{method} {path}"] = {
            code: {
                "description": reply.get("description", ""),
                "content": {media: compact_schema(item.get("schema", {}))
                            for media, item in reply.get("content", {}).items()}
            }
            for code, reply in op["responses"].items()
        }
        content = op.get("requestBody", {}).get("content", {})
        if content:
            operations[f"{method} {path}"] = {
                media: compact_schema(body["schema"]) for media, body in content.items()
            }
    components = {}
    def collect(node):
        if isinstance(node, list):
            for item in node:
                collect(item)
        elif isinstance(node, dict):
            if "$ref" in node:
                prefix = "#/components/schemas/"
                ref = node["$ref"]
                if not ref.startswith(prefix):
                    raise ValueError(f"Unsupported schema reference {ref}")
                name = ref[len(prefix):]
                if name not in components:
                    components[name] = compact_schema(spec["components"]["schemas"][name])
                    collect(components[name])
            for item in node.values():
                collect(item)
    collect(operations)
    collect(responses)
    return {"operations": operations, "responses": responses, "components": {"schemas": components}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec", type=Path)
    parser.add_argument("--refresh-docs", action="store_true", help="Update documented response codes and offline request schemas")
    args = parser.parse_args()
    spec = json.loads(args.spec.read_text())
    catalog = json.loads(CATALOG.read_text())
    local = {(o["method"], o["path"]): o for o in catalog}
    remote = {(m.upper(), p): v for p, ops in spec["paths"].items()
              for m, v in ops.items() if m in METHODS}
    errors = []
    if len(local) != len(catalog):
        errors.append("duplicate operation in catalog")
    for key in sorted(local.keys() | remote.keys()):
        if key not in local or key not in remote:
            errors.append(f"{key}: {'new' if key in remote else 'retired'} operation")
            continue
        op, live = local[key], remote[key]
        if args.refresh_docs:
            op["responses"] = sorted(live["responses"])
        body = live.get("requestBody", {})
        content = body.get("content", {})
        declared = live.get("parameters", [])
        if (parameters(op["parameters"]) != parameters(declared)
                or sorted(op["request_types"]) != sorted(content)
                or sorted(op["responses"]) != sorted(live["responses"])):
            errors.append(f"{key}: operation contract changed")
        by_name = {(p["in"], p["name"]): p for p in declared}
        for p in op["parameters"]:
            parameter = by_name.get((p["in"], p["name"]), {})
            schema = parameter.get("schema", {})
            docs = parameter.get("description", "").strip()
            if args.refresh_docs:
                p["schema"] = {k: v for k, v in schema.items() if k != "title"}
                if docs:
                    p["description"] = docs
                else:
                    p.pop("description", None)
            if p.get("description", "") != docs:
                errors.append(f"{key}: parameter description changed for {p['name']}")
            if p["in"] == "query" and p.get("repeatable", False) != has_array(schema):
                errors.append(f"{key}: query multiplicity changed for {p['name']}")
            if p.get("schema") != {k: v for k, v in schema.items() if k != "title"}:
                errors.append(f"{key}: schema changed for {p['name']}")
        if key[1].startswith("/v1/agent/") and content:
            schema = next(iter(content.values()))["schema"]
            if (set(op.get("body_fields", [])) != field_names(spec, schema)
                    or op.get("body_required", False) != body.get("required", False)):
                errors.append(f"{key}: Agent command body changed")
        for media, details in op.get("input", {}).items():
            schema = body_schema(spec, content.get(media, {}).get("schema", {}))
            if (sorted(details["fields"]) != sorted(schema.get("properties", {}))
                    or sorted(details["required"]) != sorted(schema.get("required", []))
                    or op["body_required"] != body.get("required", False)):
                errors.append(f"{key}: request body changed for {media}")
    if errors:
        sys.exit("\n".join(errors))
    schemas = public_schemas(spec, remote)
    if args.refresh_docs:
        CATALOG.write_text(json.dumps(catalog, indent=2, ensure_ascii=False) + "\n")
        SCHEMAS.write_text(json.dumps(schemas, indent=2, ensure_ascii=False, sort_keys=True) + "\n")
    elif schemas != json.loads(SCHEMAS.read_text()):
        sys.exit("Public request schemas changed; review the documentation and refresh the snapshot.")
    print(f"{len(local)} public operations match; {sum(p.startswith('/v1/agent/') for _, p in local)} Agent operations.")


if __name__ == "__main__":
    main()
