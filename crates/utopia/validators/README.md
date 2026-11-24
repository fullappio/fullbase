# utopia-validators

The checks of [`utopia-php/validators`](../../../packages/validators) as PHP runs them: booleans,
integers, floats, numbers, ranges, ports, hex colors, text, identifiers, white lists, substrings,
DNS labels, hostnames, domains, hosts, IP addresses, URLs and phone numbers (over `php-std`'s ports of
`filter_var()`, `parse_url()` and `Uri\Rfc3986\Uri`). Each function is the body of a PHP
validator's method, over a value as PHP sees it (`Input`), with the same coercions
(`is_numeric()`, `$value + 0`), comparisons and messages. The validator classes, and the state
their constructors keep, live in the PHP extension (`crates/extension`), which passes it in.

It also holds the checks Appwrite and `utopia-php/database` build on top, because the Worker
exposes the same messages:

- [`key`]: `Key`, `UID`, `CustomId`, `KeywordId`, `CompoundUID` and `ProjectId`.
- [`roles`]: `Role` and `Permission` parsing, and the `Roles`/`Permissions` validators with
  `Roles::CONFIG`'s identifier and dimension rules, plus `Permission::aggregate()`.
- [`query`]: `Query\Filter`, `Query\Limit`, `Query\Offset`, `Query\Cursor`, `Query\Order` and
  `Query\Select`, over a decoded query (`Query`, `Operand`, `Json`) and a collection schema
  (`Column`, `Schema`). The wire form (JSON, or a `Utopia\Database\Query` object) stays with the
  caller.
- [`structure`]: the inline `attributes` and `indexes` arrays of a collection or table create,
  including `Attribute::resolve()`'s shorthands and sizes.

```rust
use utopia_validators::{Input, Integer, Number, range};

let int8 = Integer::new(8, false).unwrap();
assert!(int8.accepts(true, Input::Str(b" 127 ")));
assert!(!int8.accepts(true, Input::Float(1.0)));
assert!(range(Number::Int(1), Number::Int(10), b"integer", Input::Str(b"5")));
```

A validator that refuses returns the reference's `getDescription()` as bytes ([`Message`]), so
a caller can answer with `Invalid query: <message>` exactly as the PHP API does.