# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `SqlState::non_character_and_non_binary_data_sent_in_pieces` (`HY019`).
- `DeclaredOdbcVersion::catalog_data_type`, the `DATA_TYPE` code a catalog
  result set reports under the declared ODBC version.

### Changed

- `StatementBackend::close_cursor` is no longer followed by a drop when the
  statement came from `Backend::prepare` and the close succeeded: core keeps the
  statement, reads its column metadata and executes it again. An implementation
  should release what the result set held there rather than in `Drop`.
- `SQLGetDescFieldW` writes each numeric field at the width `SQLSetDescField`'s
  page declares for it (`SQLSMALLINT`, `SQLINTEGER` or `SQLLEN`) instead of
  always writing an `SQLLEN`. A caller that read a narrow field through a
  pointer-sized buffer and relied on the upper bytes being overwritten must zero
  the buffer first, or read the field at its own width.

### Fixed

- `SQLExecute` runs the text `SQLPrepare` was given, with that text's own
  parameter count, when a `SQLExecDirect` on the same handle came in between.
  It ran the direct statement a second time.
- A warning (`01S07`) while writing an output parameter no longer discards the
  execution: `SQLExecDirectW` and the `SQLParamData` that completes one record
  the result set before reporting it, so it can still be fetched.
- A warning while writing one output parameter no longer stops the ones after
  it from being written. Their buffers were left untouched.
- Every output parameter written with something lost is reported: one `01S07`
  for each fractional part dropped, and `01004` for character or binary data
  longer than its buffer, which was not reported at all.
- `SQLNumParams` and `SQLDescribeParam` answer about the prepared statement
  after a `SQLExecDirect` on the same handle, whichever way the direct
  statement ran. After one with a data-at-execution parameter they answered
  about the direct statement.
- `SQLSetDescFieldW` returns `07009` for a record field at record 0 on the APD
  a statement allocated itself, and for a negative record number on an IPD or
  an explicitly allocated descriptor. Both wrote record 0.
- A parameter marker whose descriptor record holds no buffer is `07002` when
  only one of the APD and IPD has a record for it, which raising
  `SQL_DESC_COUNT` or setting a single field produces. It was an internal
  `HY000`.
- A `SQLSetDescFieldW` or `SQLSetDescRec` call that is refused changes nothing.
  It left a new default record behind, raising `SQL_DESC_COUNT`, and could
  leave an existing record half written.
- `SQLGetDescFieldW` and `SQLGetDescRecW` return `07009` for a negative record
  number on an IPD or an explicitly allocated descriptor, as they did on an ARD
  or APD. It was `SQL_NO_DATA`.
- `SQLBrowseConnectW` accepts either spelling of a credential the backend
  requires, so `User=` answers a request for `UID` and the reverse.
- An `SQL_C_CHAR` parameter whose bytes are not valid UTF-8 fails the execution
  with `22018` instead of being sent with U+FFFD substituted for each invalid
  sequence. The same holds for character data delivered through `SQLPutData`.
- Setting `SQL_DESC_TYPE`, or `SQLSetDescRec`'s *Type*, to a concise datetime or
  interval type is refused with `HY021`. It was stored as given, leaving a
  record with no usable type. Set `SQL_DESC_CONCISE_TYPE`, or the verbose type
  with `SQL_DESC_DATETIME_INTERVAL_CODE`.
- `SQLDisconnect` clears the handle's open-transaction state, so
  `SQL_ATTR_TXN_ISOLATION` can be set again before the next connect instead of
  failing with `HY011`.
- `SQL_C_DEFAULT` on a result column, through `SQLGetData` or a bound column,
  is resolved from the column's SQL type, as it already was for a parameter,
  instead of from the variant the backend returned the value in. A character
  column now arrives as `SQL_C_CHAR` where it arrived as `SQL_C_WCHAR`, and a
  column described as `SQL_INTEGER` is written as four bytes whatever the
  backend returned. A column whose SQL type the spec's table of defaults does
  not cover is resolved from the value, as before.
- With `SQL_ATTR_METADATA_ID` set, an ordinary catalog argument reaches the
  backend as the name it denotes rather than as an escaped pattern. Every
  argument of `SQLPrimaryKeys`, `SQLForeignKeys`, `SQLStatistics` and
  `SQLSpecialColumns` is ordinary, as is `CatalogName` everywhere but
  `SQLTables`. A backend comparing one literally was handed `MY\_TABLE` for a
  table named `MY_TABLE` and found nothing. Pattern-value arguments are still
  escaped. A backend that matched an ordinary argument as a pattern should
  compare it for equality instead.
- `SQLFetch` no longer stops writing bound columns at the first one that reports
  a fractional truncation (`01S07`). The remaining columns, the rows-fetched
  buffer and the row-status array are written, and each truncated column gets
  its own diagnostic record.
- `SQLExecDirectW` with a data-at-execution parameter runs the statement text it
  was given. Previously the `SQLParamData` that completed it executed a
  statement left on the handle by an earlier `SQLPrepareW` or a cursorless
  execution.
- A DSN's `User` or `Password` no longer overrides a `UID` or `PWD` given in the
  connection string, or the other way round. `ConnectParams::merge` treats the
  two spellings of each as one keyword.
- `SQLGetDescFieldW` no longer writes past an `SQLSMALLINT` or `SQLINTEGER`
  buffer.
- `SQLSetDescFieldW` unbinds a record when it sets any field other than the
  three deferred pointers, as the spec requires. A record whose type was changed
  after `SQLBindCol` kept its data pointer, so the next fetch wrote the new
  type's width into the old buffer.
- A float rendered in exponent form (`1.5E300`) that does not fit a character
  buffer is `22003` instead of being truncated into a different number with
  `01004`.
- `SQLPutData` for a fixed-length C type (`SQL_C_SLONG`, a date struct, and so
  on) sends the value. It was decoded as text, so an integer failed with `22018`
  or arrived as a different number. A second `SQLPutData` for such a parameter
  is now `HY019`.
- An output-only parameter (`SQL_PARAM_OUTPUT`, `SQL_PARAM_OUTPUT_STREAM`) is no
  longer read before execution. Its indicator could be misread as
  `SQL_DATA_AT_EXEC`, and its buffer scanned for a terminator.
- A parameter bound with a null value pointer and a non-zero length is `HY090`
  at execution instead of being sent as NULL.
- The `SQLParamData` that completes a searched update or delete affecting no
  rows returns `SQL_NO_DATA`, as `SQLExecute` already did.
- The `SQLParamData` that completes an execution writes the output parameters
  the backend returned, as `SQLExecute` does. They were discarded.
- A query timeout that expires as the backend call returns no longer leaves its
  cancel in flight. The call now returns only once `Backend::cancel` has, so the
  cancel cannot land on the connection's next statement. A call that timed out
  therefore returns after the cancel round trip rather than before it.
- `SQLGetData` accepts `SQL_ARD_TYPE` and uses the ARD record's concise type.
- The header fields of an explicitly allocated descriptor (`SQL_DESC_ARRAY_SIZE`,
  `SQL_DESC_BIND_TYPE`, `SQL_DESC_BIND_OFFSET_PTR`, `SQL_DESC_ARRAY_STATUS_PTR`)
  can be read and set through the descriptor functions before a statement
  adopts it. Setting one no longer creates a stray record.
- Setting `SQL_DESC_TYPE` to `SQL_DATETIME` or `SQL_INTERVAL` together with
  `SQL_DESC_DATETIME_INTERVAL_CODE` sets `SQL_DESC_CONCISE_TYPE`, in either
  order and through `SQLSetDescRec`.
- `SQL_DESC_COUNT` is the highest record number rather than the number of
  stored records. Records below it read as default records, and setting it
  higher is honoured.
- `SQLCloseCursor`, `SQLFreeStmt(SQL_CLOSE)` and `SQLMoreResults` leave a
  prepared statement prepared. `SQLNumResultCols`, `SQLDescribeCol` and the IRD
  failed with `HY010` afterwards, and the next `SQLExecute` prepared the text a
  second time.
- `SQLBindCol` and `SQLBindParameter` set `SQL_DESC_OCTET_LENGTH_PTR` as well as
  `SQL_DESC_INDICATOR_PTR`, and the two are honoured separately when
  `SQLSetDescField` or `SQLSetDescRec` sets them apart. A fetch writes the
  length to the length buffer and `0` or `SQL_NULL_DATA` to the indicator
  buffer; a parameter's NULL is read from the indicator buffer and its length,
  `SQL_NTS` or data-at-execution marker from the length buffer. The length
  buffer was ignored, and the indicator buffer used for both.
- An application that declared `SQL_OV_ODBC2` gets `SQL_DATE`, `SQL_TIME` and
  `SQL_TIMESTAMP` in the `DATA_TYPE` column of `SQLColumns`, `SQLGetTypeInfo`,
  `SQLProcedureColumns` and `SQLSpecialColumns`, instead of the 3.x codes.
- `SQLEndTran` under `SQL_CB_CLOSE` returns a prepared statement to the prepared
  state, so `SQLSetCursorName` is accepted again afterwards.

## [0.1.2] — 2026-12-18

### Changed

- Updated every locked dependency to its latest compatible version. The version
  requirements in `Cargo.toml` are unchanged, so a driver picks these up by
  running `cargo update` in its own workspace.

### Fixed

- `rustix`, used only by the tests through `proptest`, is now 1.1.6, which
  resolves RUSTSEC-2026-0486. Drivers built on this crate were not exposed.

## [0.1.1] — 2026-10-09

### Added

- `test_support::parse_attributes_summary_w`, behind the default-off
  `test-support` feature. It reports what the `ConfigDSNW` attribute-list parser
  read from a raw `*const u16`, so the new `parse_attributes` fuzz target can
  reach a `pub(crate)` parser from a separate crate. A driver has no reason to
  call it, and a build without the feature does not export it.
- A `parse_attributes` fuzz target, covering that parser over aligned,
  deliberately misaligned and overlong-segment buffers. It joins the per-PR
  ASAN smoke run.
- Property tests for the paths that carry no `unsafe` and so are not worth a
  fuzz target: the escape translator against a grammar of escape tokens and four
  dialects, `ConnectParams` round-tripping a whole connection string rather than
  one pair, the two parameter-conversion tables, and every `*_from_raw` swept
  across its entire input domain.
- `TypeInfoRow::with_preferred` and `TypeInfoRow::preferred`, so a driver can
  mark which of several `SQLGetTypeInfo` rows sharing a `DATA_TYPE` maps most
  closely to it.
- `conformance::type_info_preference_issues`, behind the `test-support`
  feature, which reports every shared `DATA_TYPE` without exactly one preferred
  row.

### Changed

- `SQLGetTypeInfo` orders the preferred row first among rows sharing a
  `DATA_TYPE`, before falling back to `TYPE_NAME`, as the spec's "how closely
  the data type maps" ordering requires. Previously the alphabetically first
  row led, so an application taking the first row for a `DATA_TYPE` (Power
  Query does, for `CAST` targets) could get an unrelated type. A driver that
  marks nothing is unaffected.

### Fixed

- Character data now converts to the `SQL_C_INTERVAL_*` C types, as the *SQL to
  C: Character* table requires, instead of failing with `07006`. Text of the form
  `[-]y-m` converts to the year-month C types and `[-]d hh:mm:ss[.f]` to the
  day-time ones, with months 0-11 and hours, minutes and seconds in their usual
  ranges; anything else is `22018`. Lost trailing fields (`01S07`) or an
  overflowing leading field (`22015`) behave as for an interval column, and a
  leading field too large to carry at all is `22015` too; a non-zero fraction
  digit past the ninth is `01S07`. The
  accepted shapes follow psqlODBC's `interval2istruct`, since the spec leaves
  "valid interval value" open for a column value.
- Exact numeric data (`SQL_TINYINT` to `SQL_BIGINT`, `SQL_DECIMAL`,
  `SQL_NUMERIC`) now converts to the `SQL_C_INTERVAL_*` C types too, as the *SQL
  to C: Numeric* table requires, instead of failing with `07006`. The number
  counts the target's leading field (`5` read as `SQL_C_INTERVAL_DAY` is five
  days), a dropped fraction is `01S07` and a value too large is `22015`. That
  table defines only the failure case for multi-field targets, so the same rule
  applies there: `1.5` read as `SQL_C_INTERVAL_DAY_TO_SECOND` is 1 day 12 hours.
  Approximate numerics stay `07006`, as the table's footnote [c] requires.

## [0.1.0] — 2026-08-04

First release, so this section describes what the crate offers rather than what
changed.

### Added

**The framework.** The database-independent half of an ODBC 3.80 driver, at the
`SQL_OIC_CORE` conformance level, on Linux and Windows. Implement the `Backend`
and `StatementBackend` traits and invoke `forward_ffi!` once, and the crate
generates every C entry point the standard requires. Core carries no
database-specific code, so a driver never has to fork or patch it.

**A handle is a ticket, not an address.** A `SQLHANDLE` is a slot index plus a
generation counter, looked up in a driver-owned table rather than dereferenced.
Freeing bumps that slot's generation, so every token still naming it stops
matching, and use after free becomes a clean `SQL_INVALID_HANDLE` rather than
memory corruption.

**Two threads can share one connection.** Each connection owns a lock group that
its statements and descriptors join, so a call touching a statement and its
connection takes a single lock and no ordering rule is left to get wrong.
`SQLCancel` takes no lock at all, because cancelling a slow query must not wait
for the query it is cancelling.

**Connections and transactions.** The three connect functions parse the
connection string, resolve a `DSN=` key against `odbc.ini` with explicit values
winning, and hand `Backend::connect` a typed `ConnectParams`. Attributes set
before connecting reach that call, because the spec calls setting them early the
interoperable choice. `SQLEndTran` commits or rolls back and applies the cursor
behaviour the backend declares. A driver needing an interactive login implements
`prompt::Prompter`, and core decides whether prompting is permitted from
`SQLDriverConnect`'s DriverCompletion argument.

**Statements and result sets.** Direct and prepared execution, row counts,
multiple result sets, cursor names, and `SQLFetch` over bound columns or
`SQLGetData` chunked through a buffer of any size. The ODBC escape sequences
`{fn}`, `{d}`, `{t}`, `{ts}`, `{oj}` and `{escape}` are translated by a shared
scanner driven by a per-backend `EscapeDialect`, which can rewrite a whole
scalar-function call rather than only its name, so a function whose argument
syntax differs from ODBC's stays translatable. `SQLDescribeParam` answers from
`Backend::describe_param` where a backend can ask the data source, so a client
sizing its buffers from the answer is not left guessing at `VARCHAR`.

**Value conversion is done for you.** `SQLBindParameter` records the C-side
buffer in the APD and the declared SQL type in the IPD, and core converts
between them with all three of the spec's C-to-SQL tables, character, binary
and numeric. The other direction covers the C types the standard defines, and
reports truncation as `01004`, an out-of-range value as `22003` and dropped
precision as `01S07`. Every access through an application pointer is unaligned,
because row-wise binding hands out pointers at arbitrary offsets into a packed
buffer.

**Catalog metadata.** The ten catalog functions are implemented with core owning
the result set: a backend returns typed row structs with named fields, and core
puts the columns in spec order, sorts the rows as each page mandates and places
NULLs per `Backend::null_collation`. `SQL_ATTR_METADATA_ID` normalisation and
the `SQL_ALL_*` enumerations are core's too, so a driver writes no code for
either and cannot get a column order wrong.

**Descriptors.** All five descriptor functions work over the four descriptors a
statement owns, an application can install its own through
`SQL_ATTR_APP_ROW_DESC` or `SQL_ATTR_APP_PARAM_DESC`, and one descriptor can be
shared across statements on a connection. ODBC makes a descriptor *be* the
binding, so a binding assembled through `SQLSetDescField` fetches exactly like
one made with `SQLBindCol`.

**Diagnostics.** Every handle carries its own queue, read through
`SQLGetDiagRec` and `SQLGetDiagField`, and a backend error keeps its native
error code and its causal chain rather than a flattened message string. Each FFI
function's doc comment lists every SQLSTATE in its spec diagnostics table with a
verdict, and guard tests check those lists against the transcribed tables, so a
missing or invented state fails the build.

**Cancellation and query timeouts.** `SQLCancel` on another thread signals the
backend's cancel token and returns without waiting, and a call stopped that way
reports `HY008` rather than whatever the driver's error mapping produced. A
fresh token is minted per execution, so a cancelled statement is usable again.
`SQL_ATTR_QUERY_TIMEOUT` goes to the data source first, and a backend that can
only be cancelled gets a core-side timer reporting `HYT00`, armed at `SQLFetch`
as well as at execution, because a data source may answer with column metadata
long before it has a row.

**Capability reporting.** `SQLGetInfo` answers from required `Backend` methods
wherever the answer is a claim about the data source, and from core only where
the fact is core's own or the spec defines zero as "unknown". A guard test
evaluates the defaults against two backends sharing no declaration and fails on
any answer that does not move, so a hard-coded claim about somebody else's
database cannot slip in.

**Windows is a first-class target.** The info group its Driver Manager queries
before `SQLDriverConnect` is answered without a connection, the function bitmap
is built from the exported-function list so the two cannot drift apart, and an
unknown info type gets a Driver-Manager-safe value rather than the `SQL_ERROR`
that corrupts its internal state. `ConfigDSNW` is exported for the ODBC
Administrator, with a hook so a driver's own dialog supplies the keywords.

**A conformance harness drivers can run.** The `test-support` feature exposes
the `conformance` module, so a driver's own test suite can drive core's shared
`SQLGetInfo` checks against its real backend and catch an info type whose value
contradicts another one it declared.

**Checked by more than unit tests.** Miri runs the pointer marshalling in an
interpreter that detects undefined behaviour and leaked handles, loom explores
the thread interleavings a test run happens not to produce, and cargo-fuzz
throws random input at the buffer copying under AddressSanitizer. Every
`extern "system"` entry point catches unwinds, because a panic crossing the C
boundary is itself undefined behaviour.

### Known limitations

- Results are read front to back only (`SQL_SO_FORWARD_ONLY`). `SQLFetchScroll`
  takes `SQL_FETCH_NEXT` and rejects every other orientation with `HY106`.
- No block cursors and no parameter arrays. `SQL_ATTR_ROW_ARRAY_SIZE` and
  `SQL_ATTR_PARAMSET_SIZE` are fixed at 1, and asking for more returns 1 with an
  `01S02` warning, so `SQL_GD_BLOCK` is never reported.
- No bookmarks and no positioned updates: `SQLSetPos` and `SQLBulkOperations`
  validate their arguments and then report `HYC00`.
- `SQL_ATTR_AUTO_IPD` is `SQL_FALSE`, so parameter metadata is never populated
  automatically. Bind the parameter or set the IPD fields yourself.
- No async. `Backend` is synchronous, so a driver over an async client library
  bridges internally, for example with a current-thread tokio runtime.
- The deprecated ODBC 2.x functions are not exported, because the Driver Manager
  already maps them onto the modern ones and usually does it better.
  `SQLExtendedFetch` is the exception, since it is not mapped.
- `SQL_ATTR_MAX_ROWS` and `SQL_ATTR_MAX_LENGTH` are offered to the data source
  and otherwise capped to 0 with `01S02`, never emulated, because counting rows
  in the driver after they have crossed the wire saves nothing.
- Core ships no `Prompter` implementation, because any one it could offer needs
  a browser or a window system a database-independent crate cannot choose.

[Unreleased]: https://github.com/stackabletech/stackable-odbc-core/compare/v0.1.2...HEAD
[0.1.2]: https://github.com/stackabletech/stackable-odbc-core/releases/tag/v0.1.2
[0.1.1]: https://github.com/stackabletech/stackable-odbc-core/releases/tag/v0.1.1
[0.1.0]: https://github.com/stackabletech/stackable-odbc-core/releases/tag/v0.1.0
