# Changelog
All notable changes to this project will be documented in this file. See [conventional commits](https://www.conventionalcommits.org/) for commit guidelines.

- - -
## v0.11.2 - 2027-01-02
#### Continuous Integration
- (**deny**) enforce cargo-deny advisory check and document transitive unmaintained ignores - (01c6523) - Rohit Goswami
#### Maintenance
- (**merge**) land ci/cargo-deny into develop - (e492ad3) - Rohit Goswami
- (**release**) merge develop into main for v0.11.2 - (4855db3) - Rohit Goswami
- (**release**) merge v0.11.1 back into develop - (e2652dc) - Rohit Goswami

- - -

## v0.11.1 - 2027-01-01
#### Bugfixes
- (**bibtex**) map Unicode hyphens U+2010 and U+2011 to plain hyphens - (5222fce) - Rohit Goswami
#### Documentation
- (**citation**) add top-level concept DOI to CITATION.cff and codemeta.json - (1196712) - Rohit Goswami
#### Tests
- (**bibtex**) exercise both macro-expression and folded string hyphen mapping - (352ce88) - Rohit Goswami
#### Continuous Integration
- (**macos**) drop develop push trigger and add PR-keyed concurrency - (2bfb35a) - Rohit Goswami
#### Maintenance
- (**citation**) merge concept DOI metadata into main - (e29681c) - Rohit Goswami
- (**citation**) sync main into develop - (88e4f52) - Rohit Goswami
- (**merge**) land fix/tx4t-unicode-hyphens into develop - (c76b5a5) - Rohit Goswami
- (**merge**) land ci/macos-runner-budget into develop - (d0b1489) - Rohit Goswami
- (**release**) merge develop into main for v0.11.1 - (c37f7a9) - Rohit Goswami
- (**release**) merge v0.11.0 back into develop - (cbddfa9) - Rohit Goswami

- - -

## v0.11.0 - 2026-12-30
#### Features
- (**mcp**) prompt anonymous callers to connect a free account and gate batch verify_references - (50f8060) - Rohit Goswami
#### Bugfixes
- (**resolve**) preserve ambiguity, conflicts, and incomplete status - (a56dc2a) - Rohit Goswami
- (**mcp**) reference pricing_contract via ookcite_mcp library crate - (de0314a) - Rohit Goswami
#### Documentation
- (**citation**) record the Zenodo concept DOI - (c48215d) - Rohit Goswami
#### Maintenance
- (**deps**) update curve25519-dalek to 4.1.4 for RUSTSEC-2026-0098 - (44a7a9e) - Rohit Goswami
- (**ci**) declare public actions marker and document test-only rsa exception - (206b481) - Rohit Goswami

- - -
## v0.10.0 - 2026-12-30
#### Features
- (**mcp**) expose static citation/badge resources and integration prompt - (0a99048) - Rohit Goswami
#### Tests
- (**mcp**) send Mcp-Name header on 2026-07-28 resources/read and prompts/get - (145aafe) - Rohit Goswami
- (**mcp**) include 2026-07-28 protocol _meta fields in HTTP test - (2a7b5f2) - Rohit Goswami
- (**mcp**) send Mcp-Method header on 2026-07-28 HTTP requests - (3bfb884) - Rohit Goswami
#### Maintenance
- (**merge**) land static MCP resources, integration prompt, and citation metadata - (f4d1d17) - Rohit Goswami
- (**release**) merge develop into main - (4ce86c8) - Rohit Goswami
- (**release**) merge v0.9.3 back into develop - (7fa24b7) - Rohit Goswami
#### Style
- (**mcp**) format get_prompt builder call - (2c5d1fc) - Rohit Goswami

- - -

## [v0.9.3](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.9.2..v0.9.3) - 2026-12-25
- `doctor` said "collection writes: unchecked" for every working key: the API answered its question before it looked at the write lock. It now asks the API to remove an entry from a collection that does not exist. That request reaches the lock, changes nothing, and the report says `allowed`, `refused` with the reason of the API, or `unchecked`.
- `doctor` no longer imports a file and deletes a collection to find out.

#### Bugfixes
- (**doctor**) ask about writes with a request that reaches the write lock - (5173f60) - Rohit Goswami
#### Tests
- (**bib**) name another author with a capital particle - (6ed618b) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (af57b53) - Rohit Goswami
- (**release**) merge v0.9.2 back into develop - (11c112e) - Rohit Goswami

- - -
## [v0.9.2](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.9.1..v0.9.2) - 2026-12-25
- The API answers a key that has ended or was withdrawn with the quota of an anonymous caller, 20 lookups a day, and no error. The server now names such a key: `doctor`, `usage` and `health_check` say that it is not accepted, batches and audits stop before the first lookup, and every other answer carries a line about it. `doctor` called such a key "ok".
- Make a new key at https://ookcite.turtletech.us and run `ookcite-mcp setup --key YOUR_KEY`, or unset the key to go on without an account.

#### Bugfixes
- (**credentials**) say when the API does not accept the key - (0a9c680) - Rohit Goswami
#### Continuous Integration
- build for both Mac targets on one runner - (f4dbf06) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (766f3bb) - Rohit Goswami
- (**release**) merge v0.9.1 back into develop - (1c38550) - Rohit Goswami

- - -
## [v0.9.1](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.9.0..v0.9.1) - 2026-12-24
- A client that finds no value for `${OOKCITE_API_KEY}` hands over that text itself. The server stops and names the missing key. It took the text for a key, and the API answered as for a wrong or a missing one.
- The shipped configuration names an empty default for the key, with which the server starts without one.

#### Bugfixes
- (**credentials**) refuse a key reference that the client did not fill in - (4eab0e5) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (5032804) - Rohit Goswami
- (**release**) merge v0.9.0 back into develop - (233430d) - Rohit Goswami

- - -
## v0.9.0 - 2026-12-24
#### Features
- (**connect**) publish private setup and consent-aware client measurement - (f6abe7b) - Rohit Goswami
- (**connect**) bind opted-in local lookups to an installation - (4aad3da) - Rohit Goswami
#### Bugfixes
- (**connect**) keep private lookup working without a valid journey header - (bc667cd) - Rohit Goswami
- (**setup**) report failed installs and keep the credential reference portable - (95089ef) - Rohit Goswami
- (**setup**) find the native client and the Windows npm launcher on PATH - (6cc446c) - Rohit Goswami
#### Documentation
- (**setup**) include consent and client instructions with the package - (7f5bec2) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (9d3f489) - Rohit Goswami
- (**release**) merge v0.8.13 back into develop - (4c5f7d7) - Rohit Goswami
#### Style
- (**connect**) format the measurement boundary and tests - (b3c1b78) - Rohit Goswami
- (**setup**) format the cross-directory setup check - (f2b73ff) - Rohit Goswami
- (**setup**) format native installer discovery - (dc23bf0) - Rohit Goswami

- - -

## [v0.8.13](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.8.12..v0.8.13) - 2026-12-23
#### Bugfixes
- (**export**) print a command that touches files in an imported entry too - (0496dd8) - Rohit Goswami
- (**overrides**) keep the edits of an entry whose new DOI has some - (ccd17d6) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (0cf35cc) - Rohit Goswami
- (**release**) merge v0.8.12 back into develop - (c84bdf3) - Rohit Goswami

- - -
## [v0.8.12](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.8.11..v0.8.12) - 2026-12-23
Export a bibliography again if one of these concerns it. Older versions wrote

- `@article` for an entry that was added as `@misc`, `@manual` or `@proceedings` and has no source entry on this
  machine, and `@misc` for an edited book, a section of a book or a dissertation;
- the editors of a book as its authors, and a name with the word "and" as two people. Some names with a hyphen were
  missing;
- a DOI together with its address, `Nmr` for `NMR` in a title that the publisher deposited in capitals, and a title
  such as "T < 10 K and P > 5 GPa" without the part between the two signs;
- a formula such as `$\Lambda$` in a title with a brace inside, so that the document did not compile;
- a brace without a partner as it was, so that BibTeX could not read the entries behind it.

A command that reads a file or runs a program, such as `\input`, is printed as text when it comes from a record.

For imported collections and local edits:

- Each collection has an override file of its own. "My Papers" and "My_Papers" shared one. An older file is read for
  each of them until it has its own.
- An edit stays with its entry when two entries have the same DOI, and when the DOI itself is edited.
- `enrich=true` also fills the number of a report, the chapter, the editors of a volume, the version and the article
  number.

`cite_while_writing` takes two words for the same one only when they have the same stem. "Electrode" no longer counts
for "electron", so the label `high` appears less often.

A server that was started with `serve` ends on SIGTERM. Calls that are under way get eight seconds.

#### Bugfixes
- (**discovery**) count only the same word as a shared word - (07858c6) - Rohit Goswami
- (**export**) print a command from a record instead of obeying it - (4bd0d45) - Rohit Goswami
- (**export**) keep the formulas and commands of a title whole - (bc6a04c) - Rohit Goswami
- (**export**) give every record its own entry type - (9d46060) - Rohit Goswami
- (**export**) fill every field of an imported entry with enrich=true - (398adc6) - Rohit Goswami
- (**export**) read years and markup the way they are stored - (39d85ef) - Rohit Goswami
- (**export**) keep short forms in a title in capitals - (025e4ae) - Rohit Goswami
- (**export**) print the DOI itself and compare addresses by DOI - (c49a4df) - Rohit Goswami
- (**export**) keep every author with the whole name - (acdc0cf) - Rohit Goswami
- (**export**) keep every value inside its BibTeX field - (a202169) - Rohit Goswami
- (**import**) pair entries that share a DOI by their titles - (bcf865d) - Rohit Goswami
- (**overrides**) apply cleared keys, new years and loose sources correctly - (fd8e95b) - Rohit Goswami
- (**overrides**) keep an edit with the entry it was made for - (9753ceb) - Rohit Goswami
- (**overrides**) give every collection an override file of its own - (2b54ff9) - Rohit Goswami
- (**serve**) let calls finish when the server is stopped - (f7f0451) - Rohit Goswami
#### Documentation
- describe the brace rule and list a release note once - (722a827) - Rohit Goswami
#### Continuous Integration
- test a landing branch before it reaches develop - (1a085d8) - Rohit Goswami
- audit history for files at or above 1M - (bcee22c) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (25a9006) - Rohit Goswami
- (**release**) merge v0.8.11 back into develop - (247c7ea) - Rohit Goswami

- - -
## [v0.8.11](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.8.10..v0.8.11) - 2026-12-23
#### Bugfixes
- (**check**) do not recommend a retracted published version - (92ddfdb) - Rohit Goswami
- (**check**) count the last RIS record against the limit - (666f6c4) - Rohit Goswami
- (**check**) recognise a preprint with a version in its DOI - (840f3c2) - Rohit Goswami
- (**check**) keep the text of an entry on its line - (4bbef88) - Rohit Goswami
- (**check**) accept a DOI from a title only with a year or author - (b398269) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (a0408ea) - Rohit Goswami
- (**release**) merge v0.8.10 back into develop - (07f4f56) - Rohit Goswami

- - -
## [v0.8.10](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.8.9..v0.8.10) - 2026-12-23
Check a bibliography again if an older version called it clean. The tools read which works a record gives
notice of, and not the notices about it. A retracted article passed unless its title said so, and an entry that cited the
retraction notice was called retracted. Such an entry keeps its status now and gets a line that names the article.

- Notices that Retraction Watch found count too. Their line ends in `[source: retraction-watch]`.
- `validate_doi` prints a `Notice:` line for each notice about the work, and the structured record lists them in
  `retraction.updated_by`. `retraction.update_to` is there only when the record is itself a notice.
- `cite_while_writing` does not suggest a retraction notice.
- `find_open_access_pdf` leaves out links that lead into a private network. Without a contact address it says
  `OPEN ACCESS` only for a Creative Commons licence that is in force.

#### Bugfixes
- (**discovery**) keep record text on one line - (bbfca4f) - Rohit Goswami
- (**notices**) read the notices about a work and not those it gives - (d91e1ee) - Rohit Goswami
- (**open-access**) return links to public hosts only - (73595a7) - Rohit Goswami
#### Continuous Integration
- build for macOS on Intel runners - (c86655c) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (7057d36) - Rohit Goswami
- (**release**) merge v0.8.9 back into develop - (f146e78) - Rohit Goswami

- - -
## [v0.8.9](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.8.8..v0.8.9) - 2026-12-23
Setup configures a client for the server that checked the key. With `OOKCITE_API` set, `setup --key` checked the key
there and left the address out of the client configuration, so the client sent that key to the public server. Run setup
again for such a client and renew the key.

- A key that the server refuses is not written, and an OokCite entry that already exists stays.
- A credential command that runs out of time stops the server. It went on with the key file or the keyring before.
- `OOKCITE_DASHBOARD_API` has to be an https address, or http on the same machine.

For a server with sign-in (`serve` in `oauth` mode):

- Set `OOKCITE_MCP_RESOURCE` to the public address of the endpoint when the audience is not an address.
- The account information of the issuer has to name the subject (`sub`), and signing keys are taken from the address
  of the issuer only.
- While the issuer does not answer, keys that were fetched before serve for one hour.

#### Bugfixes
- (**connect**) send sign-in codes and keys to the configured address only - (f0d21d8) - Rohit Goswami
- (**credentials**) fail closed when a credential command times out - (058ab0d) - Rohit Goswami
- (**oauth**) name only an address in the sign-in challenge - (9ba66c1) - Rohit Goswami
- (**oauth**) take signing keys and accounts from the issuer only - (6cb8b98) - Rohit Goswami
- (**providers**) keep secrets out of the provider status line - (0c3a87a) - Rohit Goswami
- (**ridley**) stop at an item page that brings nothing new - (eadc43a) - Rohit Goswami
- (**setup**) configure clients for the server that checked the key - (d0fbec4) - Rohit Goswami
- (**vangrail**) see through soft hyphens and unusual image addresses - (e99c507) - Rohit Goswami
#### Buildsystem
- (**deps**) refresh the lockfile - (f77b69d) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (c1de1ef) - Rohit Goswami
- (**release**) merge v0.8.8 back into develop - (c6deaee) - Rohit Goswami

- - -
## [v0.8.8](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.8.7..v0.8.8) - 2026-12-23
A reference that nobody wrote was given the record of another work: a search returns a first row for any text, and the
tools took it. A citation written as text now gets a record only when title, first author and year fit it.

- `batch_format`, `batch_add_to_collection` and a pasted list in `import_bibliography` name the others under `Unresolved`,
  with the closest record and its DOI. `batch_resolve` says `NO CONFIDENT MATCH` and names it too, and
  `add_to_collection` lists the candidates instead of adding one.
- A record that was taken although a point differs is repeated under `Check` with that point.
- A citation with accented letters that could not be resolved left the call without an answer.
- `npm install` ends when the archive does not match its checksum. It went on with `cargo` before.

Bibliographies and collections that were built from pasted text with an older version can contain such records. Check them
against the source.

#### Bugfixes
- (**import**) keep bare DOIs whole and read any first letter - (ab0bf2f) - Rohit Goswami
- (**npm**) end the installation when the checksum does not match - (894b999) - Rohit Goswami
- (**resolve**) take only a record that the citation names - (e233289) - Rohit Goswami
- (**search**) refuse a date with multibyte characters - (d0b9fc7) - Rohit Goswami
- (**server**) report an unresolved citation that has accents - (0cd1d5c) - Rohit Goswami
#### Continuous Integration
- run the tests of the npm installer - (dce3d3c) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (2fd072b) - Rohit Goswami
- (**release**) merge v0.8.7 back into develop - (a198a2a) - Rohit Goswami

- - -
## [v0.8.7](https://github.com/TurtleTech-ehf/ookcite-mcp/compare/v0.8.6..v0.8.7) - 2026-12-22
Over HTTP the caller is checked before the request body is read, and requests have to follow the protocol more closely:
`Accept` lists `application/json` and `text/event-stream`, `Content-Type` is `application/json`, and a tool call without
arguments leaves `arguments` out instead of sending `null`.

In `oauth` mode a token that names no audience is refused.

With `OOKCITE_API` set, `setup --key` and the startup check ask that address.

#### Bugfixes
- (**auth**) check the key at the configured API - (a7c9d66) - Rohit Goswami
- (**deps**) verify tokens with jsonwebtoken 12 - (f91577d) - Rohit Goswami
- (**deps**) raise rmcp past the unbounded tool schema cache - (e418d25) - Rohit Goswami
- (**http**) check the caller before reading the request body - (a134632) - Rohit Goswami
- (**oauth**) refuse a token that names no audience - (95d9c52) - Rohit Goswami
- (**stance**) read a negated cue as the opposite - (40438bf) - Rohit Goswami
- (**test**) point bibtex at bundled elsarticle and AIP styles - (cf6fda6) - Rohit Goswami
#### Documentation
- (**crate**) refer to published material only - (b3d96ae) - Rohit Goswami
- (**pricing**) say what the two quota columns count - (301a693) - Rohit Goswami
#### Buildsystem
- (**deps**) refresh the lockfile - (39d95a3) - Rohit Goswami
#### Continuous Integration
- run the tests on develop and build the locked versions - (88c3220) - Rohit Goswami
#### Maintenance
- (**release**) merge develop into main - (70c6d73) - Rohit Goswami
- (**repo**) leave whitespace in the bundled styles alone - (8bdf7ec) - Rohit Goswami

- - -
## v0.8.6 - 2026-12-20
#### Bugfixes
- (**errors**) mark a failed API call as a tool error - (0a62ec3) - Rohit Goswami
- (**format**) send an entry type the server accepts - (0e0e9a8) - Rohit Goswami
- (**ridley**) drop the server version from the missing-route sentence - (cd7ece6) - Rohit Goswami
- (**ridley**) keep the status on every library list failure - (bc5e3e9) - Rohit Goswami
- (**ridley**) list libraries through OokCite - (f5f4cb2) - Rohit Goswami
- (**security,mcp**) bound all remaining HTTP JSON reads, offload async audit file I/O, add setup timeout, and remove production unreachable panics - (0728b59) - Rohit Goswami
- (**usage**) decode /me counts above u32 at startup, setup and connect - (b1d3d42) - Rohit Goswami
- (**usage**) report an unlimited plan as unlimited - (5d6569e) - Rohit Goswami
#### Performance Improvements
- (**mcp**) bound 2xx JSON reads, parallelize collection BibTeX export, offload overrides, and add tt timeout - (e643d27) - Rohit Goswami
#### Tests
- (**format**) check the posted type for citation keys and batch add - (f1e3d12) - Rohit Goswami
#### Continuous Integration
- (**release,commit-lint**) wait for npm propagation before MCP publish and inline cog check - (bb55f7b) - Rohit Goswami
#### Maintenance
- (**release**) merge develop for v0.8.6 - (48b61b7) - Rohit Goswami

- - -

## v0.8.5 - 2026-12-19
#### Bugfixes
- (**audit**) preserve raw provider error markers (`status` and `Retry-After`) on failed DOI-shaped title lookups in `check_bibliography`

- - -
## v0.8.4 - 2026-12-19
#### Bugfixes
- (**mcp**) harden OAuth bearer verification, DOI path segment safety (`doi_segments_safe`), bounded LaTeX accent depth, retraction audit non-2xx/429 handling, promoted status markers, URL/capability redaction, and `Server::try_new()` error propagation - (5453cfe) - Rohit Goswami

- - -
## v0.8.3 - 2026-12-18
#### Bugfixes
- (**audit**) keep unread preprints unchecked and sync Cargo.lock in set-version.sh - (a7c93fb) - Rohit Goswami
#### Tests
- (**audit**) pass raw provider JSON Value in check_bibliography regression test - (b4183fa) - Rohit Goswami
#### Maintenance
- (**merge**) integrate fix/v9a2-preprint-unchecked-lock into develop - (1584329) - Rohit Goswami
- (**release**) merge develop for v0.8.3 - (3825062) - Rohit Goswami
#### Style
- (**audit**) format check_bibliography with crate edition - (1934fc2) - Rohit Goswami

- - -

## v0.8.2 - 2026-12-17
#### Bugfixes
- (**audit**) preserve title marks, preprint upgrades, and normalized DOI keys on local corpus hits - (4ee2d78) - Rohit Goswami
#### Maintenance
- (**merge**) integrate fix/ro6y-review-defects into develop - (7a4fa94) - Rohit Goswami
- (**release**) merge develop for v0.8.2 - (11e2af0) - Rohit Goswami

- - -

## v0.8.1 - 2026-12-17
#### Bugfixes
- (**audit**) prefer local corpus library flags in inspect_doi and check_bibliography - (fef8547) - Rohit Goswami
#### Style
- apply rustfmt across providers_io, stance, vangrail, and quota contract tests - (4dda5e7) - Rohit Goswami

- - -
## v0.8.0 - 2026-12-17
#### Features
- (**mcp**) add shared workspace tools, key status, ISBN audit, and CI action - (07426d1) - Rohit Goswami
#### Continuous Integration
- (**workflows**) declare explicit read-only top-level permissions in ci.yml - (aed62ca) - Rohit Goswami

- - -
## v0.7.2 - 2026-12-17
#### Bugfixes
- (**deps**) refresh Cargo.lock for jsonwebtoken 11 - (45f7c18) - Rohit Goswami

- - -

## v0.7.1 - 2026-12-16
#### Features
- (**cache**) scope the HTTP DOI cache per hashed credential - (1091c2a) - Rohit Goswami
#### Bugfixes
- (**test**) give the cache-scope fixture a complete article - (00d950f) - Rohit Goswami
#### Style
- use ASCII punctuation in the cache-scope test comment - (8d01c2c) - Rohit Goswami

- - -

## v0.7.0 - 2026-12-16
#### Features
- (**audit**) query OokCite local /api/v1/library/flags before external providers - (7660a48) - Rohit Goswami
- (**export**) keep metadata edits in a local override store (#2) - (1859148) - Rohit Goswami
- (**mcp**) add check_bibliography - (67e85e4) - Rohit Goswami
- (**mcp**) add cite_while_writing - (2626f61) - Rohit Goswami
- (**mcp**) add related_papers - (8af485f) - Rohit Goswami
- (**mcp**) add find_open_access_pdf - (c013d70) - Rohit Goswami
- (**mcp**) add local Ridley library tools - (6038126) - Rohit Goswami
- (**mcp**) audit a manuscript bibliography for broken and retracted entries - (5eaabfa) - Rohit Goswami
- (**metadata**) report lookup cache age - (7a112e6) - Rohit Goswami
- add citation stance classifier, vangrail bibliographic input rail, and discovery metadata - (87b5af4) - Rohit Goswami
- stricter enhanced_search validation and a stable error envelope - (53e1bf9) - Rohit Goswami
- validate_doi returns a versioned, OokCite-first work record - (aba5c7a) - Rohit Goswami
- format_citation takes a locale, emits BibTeX or RIS, and seeds the DOI - (98168d2) - Rohit Goswami
- enhanced_search accepts date, container, DOI prefix and date sort - (7d29da8) - Rohit Goswami
- open-access lookup degrades to Crossref licence and URL without an email - (b8ec8dd) - Rohit Goswami
- add a save_to_ridley tool - (f4bea42) - Rohit Goswami
#### Bugfixes
- (**batch**) preserve citation order and reject duplicate indexes - (e481c94) - Rohit Goswami
- (**bibliographic**) fold diacritics and LaTeX accents, gate partial-article cache, and clarify 401 guidance - (5a49be3) - Rohit Goswami
- (**export**) keep server citation keys and move an inbook container to booktitle (#3) - (42045f2) - Rohit Goswami
- (**limits**) align anonymous daily lookups and batch soft cap to canonical 20 - (cdb5e24) - Rohit Goswami
- (**mcp**) state the year_from range the server enforces - (40c0f21) - Rohit Goswami
- (**mcp**) make a doi.org refusal or a non-verdict a failed check with its status - (91ab57a) - Rohit Goswami
- (**mcp**) refuse a year_from that no hit can satisfy as invalid params - (a65f618) - Rohit Goswami
- (**mcp**) cap the corpus body that cite_while_writing reads - (b2ea030) - Rohit Goswami
- (**mcp**) report a provider timeout or connection failure with its cause - (e2c45fa) - Rohit Goswami
- (**mcp**) a doi.org refusal is unchecked, not an unregistered DOI - (6c3d24b) - Rohit Goswami
- (**mcp**) send only the operator's own contact email, and none by default - (7f6e3a6) - Rohit Goswami
- (**mcp**) keep a provider's 429 and 402 attached to the DOI it was reading - (864a921) - Rohit Goswami
- (**mcp**) mark unavailable Ridley inbox as error - (2578136) - Rohit Goswami
- (**mcp**) harden Ridley remote access - (d6893e0) - Rohit Goswami
- (**mcp**) align Ridley tools with local CLI - (3794064) - Rohit Goswami
- (**mcp**) keep provider redirects on https port 443 - (3e5151e) - Rohit Goswami
- (**mcp**) fail closed on audit quota, redirects, and body limits - (6472789) - Rohit Goswami
- (**providers**) turn live hosts off or point them at stubs - (3401287) - Rohit Goswami
- (**resolve**) expose lookup result diagnostics - (1dfe7c6) - Rohit Goswami
- (**resolve**) surface rejected lookup requests - (199c1ea) - Rohit Goswami
- (**transport**) classify lookup timeouts with their HTTP status - (da742bf) - Rohit Goswami
- send a literal inbox body and reject an overlong DOI - (9d6ef72) - Rohit Goswami
- lock url redaction output and scheme case - (1ec8b37) - Rohit Goswami
- stop doctor probes and diagnostics from leaking or writing - (856f795) - Rohit Goswami
- report refused collection writes and keep imported BibTeX - (e8fa408) - Rohit Goswami
- advance past a zero-width match when scanning diagnostic URLs - (0d73d75) - Rohit Goswami
- read OokCite before a collection member and on a corpus hit - (214150e) - Rohit Goswami
- keep corpus values in the record and name a real clash - (a621b37) - Rohit Goswami
- redact userinfo and query strings from diagnostic URLs - (5d1e7ab) - Rohit Goswami
- format collection-member DOIs from the full publisher record - (3ff10c9) - Rohit Goswami
- an OokCite corpus miss falls through to the publisher record - (58170d2) - Rohit Goswami
- keep ranked reverse-lookup candidates when the top score is low - (65b6ace) - Rohit Goswami
- cap reverse lookup retry delays - (b8c9584) - Rohit Goswami
- reject invalid reverse lookup responses - (b870ac3) - Rohit Goswami
- preserve mixed batch input order - (6db8208) - Rohit Goswami
- decode a percent-encoded DOI path once - (a179081) - Rohit Goswami
- do not treat an escaped dollar as a math delimiter - (ac99840) - Rohit Goswami
- refuse enrichment when any known DOI differs - (cb1b803) - Rohit Goswami
- keep an imported bibliography unchanged on export - (0f07542) - Rohit Goswami
- export the version on the current record - (fb882f5) - Rohit Goswami
- use a doi url when the doi field is malformed - (61c6491) - Rohit Goswami
- pair imported entries by identifier - (e9f40a6) - Rohit Goswami
- keep unpaired bibliography snapshots - (1805991) - Rohit Goswami
- stop citation key suffixes at zz - (f9c8673) - Rohit Goswami
- copy a stored eprint verbatim - (e60f445) - Rohit Goswami
- keep bibliography text that export was rewriting - (e220ff2) - Rohit Goswami
- disambiguate colliding citation keys without stalling - (1ac0853) - Rohit Goswami
- keep imported bibliography entries on export - (ed83da8) - Rohit Goswami
- preserve timeout errors and terminate timed-out credential process groups - (201ee55) - Rohit Goswami
- post the dashboard enqueue body for add_by_doi - (92a6ddc) - Rohit Goswami
- close the production audit findings for the HTTP server - (5056732) - Rohit Goswami
- publication-ready collection BibTeX (#1) - (7deff0c) - Rohit Goswami
#### Documentation
- (**demo**) run the new tools against a mock and capture them - (ce8db9a) - Rohit Goswami
- (**mcp**) correct the BROKEN rule, a stale comment, a test name, and pin UNCHECKED - (4ea55ab) - Rohit Goswami
- (**providers**) document the offline switch and a local run - (75edbd3) - Rohit Goswami
- tool descriptions tell an agent when OokCite is the first stop - (378e0f9) - Rohit Goswami
- describe verbatim bibliography fields and cleared enrichment - (f3af299) - Rohit Goswami
#### Tests
- pin agreement and degraded-member checks the suite skipped - (463f633) - Rohit Goswami
- shape regressions from real misses with synthetic 10.5555 fixtures - (795910b) - Rohit Goswami
- use synthetic bibliography fixtures - (a8137b7) - Rohit Goswami
- pair two different isbns with their own records - (b2d5f5d) - Rohit Goswami
#### Buildsystem
- (**pixi**) add a pixi environment - (7997d29) - Rohit Goswami
#### Refactors
- (**server**) extract providers_io, probes, tests, and pricing_contract - (370b953) - Rohit Goswami
#### Maintenance
- (**deps**) upgrade jsonwebtoken to v11 with rust_crypto and use_pem - (1da985c) - Rohit Goswami
- (**standards**) adopt TurtleTech developer standards v0.5.2 - (5f58bc1) - Rohit Goswami

- - -
## v0.6.5 - 2026-10-04
#### Features
- (**mcp**) speak protocol revision 2026-07-28 - (c4a0cc0) - Rohit Goswami

- - -
## v0.6.4 - 2026-10-04
#### Bugfixes
- (**mcp**) report a 429 with Retry-After instead of a miss - (04248ea) - Rohit Goswami
- (**cli**) setup --help does not write client config - (644bd66) - Rohit Goswami

- - -
## v0.6.3 - 2026-10-04
#### Bugfixes
- (**mcp**) retry reference checks and batch collection adds through a 503 - (f5db978) - Rohit Goswami

- - -
## v0.6.2 - 2026-09-11
#### Features
- (**auth**) load referenced credentials at startup - (ef1f8a1) - Rohit Goswami
- (**connect**) add fallback and transactional installation - (0e58f40) - Rohit Goswami
- (**connect**) implement browser and device authorization - (8f65c1c) - Rohit Goswami
- (**connect**) secure PKCE and credential primitives - (d181f27) - Rohit Goswami
- (**credentials**) add transactional credential stores - (a3a12d9) - Rohit Goswami
- (**mcp**) point rate-limit and quota-refusal messages at signup - (58f6341) - Rohit Goswami
- (**setup**) connect OokCite through secure credential references - (c1cd19d) - Rohit Goswami
#### Bugfixes
- (**conversion**) preserve OokCite signup context - (9050e34) - Rohit Goswami
- (**reverse**) stop rendering the resolved paper twice - (ffe081e) - Rohit Goswami
- (**reverse**) retry /reverse once on 503/504 without falling back to /resolve - (46b988d) - Rohit Goswami
#### Documentation
- (**mcp**) teach secure browser connection - (0334f47) - Rohit Goswami
#### Tests
- (**connect**) specify fallback and resumable installation - (23a868d) - Rohit Goswami
- (**connect**) specify dashboard authorization protocol - (9f12f90) - Rohit Goswami
- (**connect**) specify browser and credential contracts - (1cbb103) - Rohit Goswami
- (**credentials**) preserve retrieval timeout configuration - (b147b3c) - Rohit Goswami
- (**credentials**) specify process configuration loading - (d6b0e75) - Rohit Goswami
- (**credentials**) specify platform storage and loading - (c87457f) - Rohit Goswami
- (**docs**) specify secure connection guidance - (2bca3d7) - Rohit Goswami
- (**setup**) specify connected installation CLI - (05fba75) - Rohit Goswami
#### Maintenance
- (**deps**) lock secure connection support - (0da9106) - Rohit Goswami
- (**deps**) lock credential contract fixtures - (dd79fb2) - Rohit Goswami
#### Style
- apply Rust formatting - (88a3293) - Rohit Goswami

- - -

## v0.6.1 - 2026-08-14
#### Bugfixes
- (**registry**) declare mcpName so the registry can verify package ownership - (d655ae7) - Rohit Goswami

- - -

## v0.6.0 - 2026-08-14
#### Features
- (**endpoints**) register the ten unwired API operations - (6d895fd) - Rohit Goswami
- (**helpers**) format usage, batch resolve, and entry metadata edits - (e4d4210) - Rohit Goswami
- (**mcp**) add ten tools for the previously unreachable operations - (dd6d813) - Rohit Goswami
#### Continuous Integration
- (**registry**) publish the MCP registry listing on every tag - (5469ecb) - Rohit Goswami

- - -

## v0.5.1 - 2026-08-14
#### Bugfixes
- (**contract**) restore the npm README mirror and re-anchor the plan gate - (2973ac9) - Rohit Goswami

- - -

## v0.5.0 - 2026-08-14
#### Features
- (**mcp**) ship a credential helper that keeps the key out of client config - (7448748) - Rohit Goswami
- (**mcp**) upfront quota and collection membership for batches - (fc912ee) - Rohit Goswami
- (**mcp**) doctor tool, mutate policy, setup-help errors - (9a1fea5) - Rohit Goswami
- (**mcp**) tool annotations, faster startup, multi-client setup docs - (540fc5d) - Rohit Goswami
- (**registry**) publish an MCP registry manifest - (86402fb) - Rohit Goswami
#### Bugfixes
- (**batch**) preserve DOI rate limits - (69c66e7) - Rohit Goswami
- (**ci**) satisfy retry status lint - (6e5a883) - Rohit Goswami
- (**ci**) satisfy Rust 1.97 option lint - (99eaf1c) - Rohit Goswami
- (**ci**) place tests after module items - (b00ecbe) - Rohit Goswami
- (**contract**) align published OokCite capabilities - (58393d2) - Rohit Goswami
- (**debug**) include candidate diagnostics - (e2f32a1) - Rohit Goswami
- (**debug**) render final candidate lists - (476ee90) - Rohit Goswami
- (**debug**) tag text resolve requests - (67ea984) - Rohit Goswami
- (**diagnostics**) align anonymous quota guidance - (137cc3f) - Rohit Goswami
- (**http**) stop retrying rate limits - (330f8d8) - Rohit Goswami
- (**mcp**) membership-only meta for batches; preflight group_cite/keys - (611758a) - Rohit Goswami
- (**quota**) align anonymous client guidance - (2d9cd0b) - Rohit Goswami
- (**resolve**) check the resolver answer against the ranked candidates - (6889a7f) - Rohit Goswami
- (**reverse**) use /api/v1/reverse and show authors - (5eb5628) - Rohit Goswami
#### Documentation
- (**grok**) add plugin surface and Grok Build setup - (5eec877) - Rohit Goswami
- (**setup**) publish portable MCP configuration - (c36fd94) - Rohit Goswami
- source layout, lib crate map, and Unreleased changelog - (8350b1f) - Rohit Goswami
#### Tests
- (**batch**) stop DOI fallback after rate limit - (24b458e) - Rohit Goswami
- (**contract**) assert current plan guidance - (d0a3939) - Rohit Goswami
- (**contract**) use current OokCite plan fixtures - (8cb2be0) - Rohit Goswami
- (**contract**) cover npm and feature gates - (050778c) - Rohit Goswami
- (**debug**) require candidate diagnostics - (5c2a656) - Rohit Goswami
- (**debug**) cover candidate-list responses - (1ec643d) - Rohit Goswami
- (**debug**) require tagged resolve input - (43bd415) - Rohit Goswami
- (**http**) reject retries after rate limits - (65a2a7a) - Rohit Goswami
- (**quota**) cover paid plan limits and prices - (78ae753) - Rohit Goswami
- (**quota**) pin public OokCite limits - (c4d7b45) - Rohit Goswami
#### Refactors
- (**mcp**) move each tool's trigger into its own description - (f1b62bb) - Rohit Goswami
- (**test**) parse OokCite plan rows structurally - (9e5cb9b) - Rohit Goswami
- split main.rs into focused modules - (d50538d) - Rohit Goswami
#### Style
- (**contract**) apply Rust formatting - (ea7f3c5) - Rohit Goswami
- apply rustfmt - (c1352b8) - Rohit Goswami

- - -

## Unreleased
#### Features
- (**mcp**) audit a manuscript BibTeX file for broken DOIs and publisher retractions
- (**mcp**) tool annotations (read-only / destructive / idempotent hints) on shipped tools for protocol-aware clients
- (**startup**) skip blocking auth/npm probes on MCP connect by default (`OOKCITE_STARTUP_PROBES=1` restores them on stderr)
- (**http**) shared API client with connect timeout, pool reuse, and TCP keepalive
#### Bugfixes
- (**mcp**) keep an audit on the anonymous cap until `/me` confirms remaining lookups, and reject a bad key before doi.org
- (**mcp**) follow provider redirects only to https port 443 on the configured hosts, cap provider bodies, and treat a handle without `responseCode` 1 as unregistered
- (**mcp**) limit bibliography bytes, entries, and field length
- (**http**) refuse an MCP request body over the documented byte limit
- (**reverse**) retry `/reverse` once on 503/504 after Retry-After (or 2s); do not fall through to `/resolve`
#### Refactors
- (**structure**) split binary `main.rs` into `server`, `tool_args`, `cli`, `collection_entries`, `resolve_helpers`, `http_error`, `constants` (behavior unchanged; see README Source layout)
#### Documentation
- (**readme**) source layout, contributing checks, entry_id/DOI remove notes (carried from v0.4.10)
- (**crate**) `lib.rs` documents binary module map and public `endpoints` surface
- (**grok**) Grok Build plugin surface (`.mcp.json`, `plugin.json`) and client setup in README/npm README
- (**clients**) setup prints Grok/Claude/Codex-specific install paths; README covers env knobs and batch/destructive usage tips

- - -
## v0.4.10 - 2026-06-22
#### Bugfixes
- (**collections**) resolve entry IDs by DOI alias for remove/search - (60f8b4f) - Rohit Goswami
#### Documentation
- (**mcp**) document entry_id and DOI alias remove/search workflow - (d0d1d61) - Rohit Goswami

- - -
## v0.4.9 - 2026-06-13
#### Bugfixes
- (**collections**) surface entry deletion results - (cc44ec8) - Rohit Goswami
- (**reverse**) reject unconfident live retries - (202f7dd) - Rohit Goswami
- (**reverse**) retry weak local matches live - (12ffd64) - Rohit Goswami
#### Tests
- (**collections**) cover mcp entry deletion flow - (093a88e) - Rohit Goswami
- (**contract**) refresh encrypted fixture - (e96c67f) - Rohit Goswami
- (**contract**) refresh OpenAPI fixture - (d4d0932) - Rohit Goswami
#### Continuous Integration
- (**release**) pin npm trusted publishing cli - (2e2d61a) - Rohit Goswami
- (**release**) use trusted npm publishing - (796b381) - Rohit Goswami
#### Maintenance
- (**npm**) normalize repository url - (3d7da56) - Rohit Goswami
#### Style
- (**clippy**) simplify collection lookup - (71034f9) - Rohit Goswami
- (**reverse**) match release formatting - (7c31d55) - Rohit Goswami

- - -

## v0.4.6 - 2026-04-23
#### Bugfixes
- (**validate**) share doi lookup semantics with verify_references - (a537de5) - Rohit Goswami
#### Documentation
- (**mcp**) clarify restart and collection workflow - (39c6251) - Rohit Goswami

- - -

Changelog generated by [cocogitto](https://github.com/cocogitto/cocogitto).
