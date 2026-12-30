//! Static MCP resources and integration prompt exposed by `ookcite-mcp`.
//!
//! Resources carry the self-contained OokCite integration guide, self-hosted
//! badge snippet catalogue, and embedded `CITATION.cff` / `codemeta.json`
//! descriptors so MCP clients can inspect citation metadata without making
//! extra network calls.

use rmcp::model::{
    GetPromptResult, JsonObject, Prompt, PromptArgument, PromptMessage, Resource, ResourceContents,
    Role,
};

pub(crate) const GUIDE_URI: &str = "ookcite://guide/llms.txt";
pub(crate) const BADGES_URI: &str = "ookcite://guide/badges";
pub(crate) const CITATION_CFF_URI: &str = "ookcite://citation/cff";
pub(crate) const CODEMETA_URI: &str = "ookcite://citation/codemeta";
pub(crate) const CITE_AND_BADGE_PROMPT: &str = "cite_and_badge_project";

const CITATION_CFF_BODY: &str = include_str!("../../CITATION.cff");
const CODEMETA_BODY: &str = include_str!("../../codemeta.json");

const GUIDE_BODY: &str = "\
# OokCite Integration and Citation Verification Guide

> Canonical web reference: https://ookcite.turtletech.us/llms.txt
> Full site mirror: https://ookcite.turtletech.us/llms-full.txt

## Scope and verification contract

- OokCite resolves, verifies, and formats scholarly citation **metadata** (titles,
  authors, years, journals, DOIs, ISBNs, BibTeX, RIS, and 2,864+ CSL styles).
- OokCite does **not** fetch PDFs or full-text manuscripts (`find_open_access_pdf`
  only returns legal open-access landing or PDF URLs).
- Never invent a DOI, ISBN, or publication year from memory. Verify every identifier
  against Crossref/DataCite/Zenodo/OpenAlex using `validate_doi`, `verify_references`,
  or `audit_bibliography`.
- A registered DOI can still point to a different paper than claimed: pass claim fields
  (year, journal, volume, pages) and treat `MISMATCH` as a failed check.
- Prefer batch tools (`verify_references`, `batch_format`, `batch_add_to_collection`,
  `import_bibliography`) over repeated single-item calls.

## Key public resources

- Web app: https://ookcite.turtletech.us/app
- CSL style directory: https://ookcite.turtletech.us/styles
- Community badge builder: https://ookcite.turtletech.us/community
- Self-hosted badges reference (MCP resource): `ookcite://guide/badges`
- Package citation metadata (MCP resources): `ookcite://citation/cff` and `ookcite://citation/codemeta`
";

const BADGES_BODY: &str = "\
# OokCite Self-Hosted Badges and Snippets

All badge assets are served directly from `https://ookcite.turtletech.us` with
permissive CORS headers, explicit pixel dimensions, and WCAG AA contrast.

## Direct SVG assets

| Variant | Size | URL |
|---------|------|-----|
| Dark pill | 172x36 | `https://ookcite.turtletech.us/ookcite-badge.svg` |
| Light pill | 172x36 | `https://ookcite.turtletech.us/ookcite-badge-light.svg` |
| Dark shield | 98x20 | `https://ookcite.turtletech.us/ookcite-shield.svg` |
| Light shield | 98x20 | `https://ookcite.turtletech.us/ookcite-shield-light.svg` |
| Style count shield | 154x20 | `https://ookcite.turtletech.us/ookcite-styles-shield.svg` |

## Shields.io dynamic JSON endpoints

- Verified bibliography badge: `https://ookcite.turtletech.us/badge-endpoint.json`
- Uses OokCite badge: `https://ookcite.turtletech.us/uses-badge-endpoint.json`

## Adaptive HTML (`prefers-color-scheme`)

```html
<a href=\"https://ookcite.turtletech.us\" rel=\"noopener\">
  <picture>
    <source media=\"(prefers-color-scheme: dark)\" srcset=\"https://ookcite.turtletech.us/ookcite-badge.svg\" />
    <source media=\"(prefers-color-scheme: light)\" srcset=\"https://ookcite.turtletech.us/ookcite-badge-light.svg\" />
    <img src=\"https://ookcite.turtletech.us/ookcite-badge.svg\" alt=\"References verified with OokCite\" width=\"172\" height=\"36\" />
  </picture>
</a>
```

## Markdown

```markdown
[![References verified with OokCite](https://ookcite.turtletech.us/ookcite-shield.svg)](https://ookcite.turtletech.us)
```

Replace the link target with `https://ookcite.turtletech.us/s/<share_token>` when
linking to a published OokCite collection.
";

struct StaticResource {
    uri: &'static str,
    name: &'static str,
    title: &'static str,
    description: &'static str,
    mime_type: &'static str,
    body: &'static str,
}

const RESOURCES: &[StaticResource] = &[
    StaticResource {
        uri: GUIDE_URI,
        name: "ookcite-guide",
        title: "OokCite integration and verification guide",
        description: "Concise citation verification contract, batch tool guidance, and canonical web documentation links for OokCite.",
        mime_type: "text/markdown",
        body: GUIDE_BODY,
    },
    StaticResource {
        uri: BADGES_URI,
        name: "ookcite-badges",
        title: "OokCite self-hosted badges and snippet guide",
        description: "Dark/light SVG badge URLs, Shields.io JSON endpoints, and adaptive HTML/Markdown snippets for project READMEs.",
        mime_type: "text/markdown",
        body: BADGES_BODY,
    },
    StaticResource {
        uri: CITATION_CFF_URI,
        name: "ookcite-mcp-citation-cff",
        title: "ookcite-mcp CITATION.cff",
        description: "Citation File Format (CFF 1.2.0) software citation descriptor for ookcite-mcp.",
        mime_type: "text/yaml",
        body: CITATION_CFF_BODY,
    },
    StaticResource {
        uri: CODEMETA_URI,
        name: "ookcite-mcp-codemeta",
        title: "ookcite-mcp CodeMeta 3.0 JSON-LD",
        description: "CodeMeta 3.0 machine-readable scholarly software metadata for ookcite-mcp.",
        mime_type: "application/ld+json",
        body: CODEMETA_BODY,
    },
];

pub(crate) fn list_resources() -> Vec<Resource> {
    RESOURCES
        .iter()
        .map(|entry| {
            Resource::new(entry.uri, entry.name)
                .with_title(entry.title)
                .with_description(entry.description)
                .with_mime_type(entry.mime_type)
                .with_size(entry.body.len() as u64)
        })
        .collect()
}

pub(crate) fn read_resource(uri: &str) -> Result<ResourceContents, rmcp::ErrorData> {
    let entry = RESOURCES
        .iter()
        .find(|candidate| candidate.uri == uri)
        .ok_or_else(|| {
            rmcp::ErrorData::resource_not_found(format!("Unknown resource URI: {uri}"), None)
        })?;
    Ok(ResourceContents::text(entry.body, entry.uri).with_mime_type(entry.mime_type))
}

pub(crate) fn list_prompts() -> Vec<Prompt> {
    vec![Prompt::new(
        CITE_AND_BADGE_PROMPT,
        Some(
            "Build a verified citation audit workflow, software citation metadata checklist, and adaptive OokCite README badge snippet for a project.",
        ),
        Some(vec![
            PromptArgument::new("project_name")
                .with_title("Project name")
                .with_description("Optional repository or project name to reference in the workflow.")
                .with_required(false),
            PromptArgument::new("share_token")
                .with_title("Collection share token")
                .with_description(
                    "Optional public OokCite share token (links the badge to https://ookcite.turtletech.us/s/<token>).",
                )
                .with_required(false),
            PromptArgument::new("style")
                .with_title("CSL citation style")
                .with_description(
                    "Optional CSL style identifier for formatted references (defaults to apa).",
                )
                .with_required(false),
        ]),
    )
    .with_title("Cite and badge a project with OokCite")]
}

fn optional_string_arg(
    arguments: Option<&JsonObject>,
    key: &str,
) -> Result<Option<String>, rmcp::ErrorData> {
    let Some(map) = arguments else {
        return Ok(None);
    };
    let Some(val) = map.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let text = val.as_str().ok_or_else(|| {
        rmcp::ErrorData::invalid_params(format!("Prompt argument '{key}' must be a string"), None)
    })?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

fn validate_share_token(token: &str) -> Result<&str, rmcp::ErrorData> {
    if token.len() > 128
        || !token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err(rmcp::ErrorData::invalid_params(
            "Prompt argument 'share_token' must contain only ASCII letters, digits, '-' or '_'",
            None,
        ));
    }
    Ok(token)
}

pub(crate) fn get_prompt(
    name: &str,
    arguments: Option<&JsonObject>,
) -> Result<GetPromptResult, rmcp::ErrorData> {
    if name != CITE_AND_BADGE_PROMPT {
        return Err(rmcp::ErrorData::invalid_params(
            format!("Unknown prompt: {name}"),
            None,
        ));
    }

    let project_name = optional_string_arg(arguments, "project_name")?
        .unwrap_or_else(|| "this project".to_string());
    let style = optional_string_arg(arguments, "style")?.unwrap_or_else(|| "apa".to_string());
    let share_token = optional_string_arg(arguments, "share_token")?;
    let badge_href = match share_token.as_deref() {
        Some(token) => {
            let clean = validate_share_token(token)?;
            format!("https://ookcite.turtletech.us/s/{clean}")
        }
        None => "https://ookcite.turtletech.us".to_string(),
    };

    let text = format!(
        "Prepare verified citations and an adaptive OokCite badge for {project_name}.\n\n\
         1. Audit existing references: run `audit_bibliography` on any `.bib` files and \
            `verify_references` on cited DOIs or plaintext references. Treat any unregistered \
            DOI, retraction notice, or metadata `MISMATCH` as a blocking defect.\n\
         2. Preserve scholarly software metadata: verify `CITATION.cff` (version, date-released, \
            ORCID, license, repository-code) and `codemeta.json` (CodeMeta 3.0). Use \
            `format_citation` or `batch_format` with CSL style `{style}` for formatted outputs.\n\
         3. Add the self-hosted adaptive OokCite badge to the README or docs footer \
            (see MCP resource `{BADGES_URI}` for shield and Shields.io variants):\n\n\
         ```html\n\
         <a href=\"{badge_href}\" rel=\"noopener\">\n\
           <picture>\n\
             <source media=\"(prefers-color-scheme: dark)\" srcset=\"https://ookcite.turtletech.us/ookcite-badge.svg\" />\n\
             <source media=\"(prefers-color-scheme: light)\" srcset=\"https://ookcite.turtletech.us/ookcite-badge-light.svg\" />\n\
             <img src=\"https://ookcite.turtletech.us/ookcite-badge.svg\" alt=\"References verified with OokCite\" width=\"172\" height=\"36\" />\n\
           </picture>\n\
         </a>\n\
         ```"
    );

    Ok(
        GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)]).with_description(
            format!(
            "Verified citation checklist and adaptive OokCite badge workflow for {project_name}."
        ),
        ),
    )
}
