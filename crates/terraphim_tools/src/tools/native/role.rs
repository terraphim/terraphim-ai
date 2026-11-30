//! Role and configuration tools over `terraphim_service` (`native`).
//!
//! Ported from terraphim-clients `crates/terraphim_mcp_server/src/lib.rs`:
//! `search`, `update_config_tool`, `build_autocomplete_index`,
//! `autocomplete_terms`, `autocomplete_with_snippets`, `find_matches`,
//! `replace_matches`, `extract_paragraphs_from_automata`, `load_thesaurus`
//! and `is_all_terms_connected_by_path`. Output text is unchanged.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};
use terraphim_automata::matcher::{extract_paragraphs_from_automata, find_matches};
use terraphim_automata::{AutocompleteConfig, AutocompleteIndex, AutocompleteResult};
use terraphim_config::Config;
use terraphim_service::TerraphimService;
use terraphim_types::{
    Document, Layer, NormalizedTermValue, RelevanceFunction, RoleName, SearchQuery, Thesaurus,
};

use crate::args::Args;
use crate::registry::{BuiltinTool, ToolContext, builtin};
use crate::result::{Content, ToolError, ToolOutput, ToolResult};
use crate::spec::{ToolAnnotations, ToolSpec, capability};
use crate::tools::autocomplete::{AutocompleteState, prefix_fuzzy_suggestions};
use crate::tools::native::dispatcher_internal;
use crate::tools::thesaurus::thesaurus_preview;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// URI of a document embedded in a search result.
fn document_uri(document_id: &str) -> String {
    format!("terraphim://{document_id}")
}

/// A document as the MCP server's resource mapper rendered it.
fn document_content(document: &Document) -> Content {
    let mut text = format!("# {}\n\n", document.title);
    text.push_str(&document.body);
    if let Some(tags) = &document.tags {
        text.push_str("\n\n**Tags:**\n\n");
        for tag in tags {
            text.push_str(&format!("- {tag}\n"));
        }
    }
    Content::resource(document_uri(&document.id), text)
}

fn rank_expanded_documents(
    graph: &mut terraphim_rolegraph::RoleGraph,
    canonical: &str,
    documents: &mut [Document],
) -> Result<(), BoxError> {
    documents.sort_by(|a, b| {
        a.source_haystack
            .cmp(&b.source_haystack)
            .then_with(|| a.id.cmp(&b.id))
    });
    let keys: Vec<_> = documents
        .iter()
        .map(|document| serde_json::to_string(&(&document.source_haystack, &document.id)))
        .collect::<Result<_, _>>()?;
    for (key, document) in keys.iter().zip(documents.iter()) {
        graph.insert_document(key, document.clone());
    }
    let ranks: HashMap<_, _> = graph
        .query_graph(canonical, None, None)?
        .into_iter()
        .map(|(id, document)| (id, document.rank))
        .collect();
    for (key, document) in keys.iter().zip(documents.iter_mut()) {
        document.rank = Some(ranks.get(key).copied().unwrap_or(0));
    }
    Ok(())
}

fn search_query(
    term: impl Into<String>,
    role: &RoleName,
    limit: Option<usize>,
    skip: Option<usize>,
) -> SearchQuery {
    SearchQuery {
        search_term: NormalizedTermValue::from(term.into()),
        search_terms: None,
        operator: None,
        role: Some(role.clone()),
        limit,
        skip,
        layer: Layer::default(),
        include_pinned: false,
        min_quality: None,
    }
}

/// Search one role. An exact authored KG concept expands to its synonyms, and
/// the union is ranked once through the role graph; anything else is a plain
/// service search. Pagination applies after deduplication.
async fn search_role_documents(
    ctx: &ToolContext,
    service: &mut TerraphimService,
    query: &str,
    role_name: &RoleName,
    limit: Option<i32>,
    skip: Option<i32>,
) -> Result<Vec<Document>, BoxError> {
    let role = ctx
        .require_config_state()?
        .get_role(role_name)
        .await
        .ok_or_else(|| format!("Role '{role_name}' not found in configuration"))?;
    let mut terms = vec![query.to_owned()];
    let mut expansion_graph = None;
    if role.relevance_function == RelevanceFunction::TerraphimGraph {
        let thesaurus = service.ensure_thesaurus_loaded(role_name).await?;
        let normalised_query = NormalizedTermValue::from(query.trim());
        if let Some(matched) = find_matches(query.trim(), &thesaurus, false)?
            .into_iter()
            .find(|matched| NormalizedTermValue::from(matched.term.as_str()) == normalised_query)
        {
            let canonical = matched.normalized_term.value;
            terms.clear();
            terms.extend(
                (&thesaurus)
                    .into_iter()
                    .filter(|(_, term)| term.value == canonical)
                    .map(|(alias, _)| alias.to_string()),
            );
            terms.push(canonical.to_string());
            terms.sort();
            terms.dedup();
            expansion_graph = Some((
                terraphim_rolegraph::RoleGraph::new_sync(role_name.clone(), thesaurus)?,
                canonical,
            ));
        }
    }
    let Some((mut graph, canonical)) = expansion_graph else {
        // Preserve existing pagination and ordering for non-KG and free-text
        // queries instead of widening their underlying retrieval.
        return Ok(service
            .search(&search_query(
                query,
                role_name,
                limit.map(|value| value as usize),
                skip.map(|value| value as usize),
            ))
            .await?);
    };
    let mut documents = HashMap::new();
    for term in terms {
        // Apply pagination once to the merged, deduplicated documents.
        for document in service
            .search(&search_query(term, role_name, None, None))
            .await?
        {
            let key = (document.source_haystack.clone(), document.id.clone());
            let entry = documents.entry(key).or_insert_with(|| document.clone());
            if document.rank > entry.rank {
                *entry = document;
            }
        }
    }
    let mut documents: Vec<Document> = documents.into_values().collect();
    // Per-query ranks describe different haystacks and cannot be merged as
    // scores. Rank the union once with the RoleGraph engine, inserting in
    // identity order to keep repeated calls deterministic.
    rank_expanded_documents(&mut graph, canonical.as_str(), &mut documents)?;
    // A stable identity tie-breaker makes synonym and canonical pagination
    // agree, independent of the haystack map's iteration order.
    documents.sort_by(|a, b| {
        b.rank
            .cmp(&a.rank)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.source_haystack.cmp(&b.source_haystack))
    });
    Ok(documents
        .into_iter()
        .skip(skip.unwrap_or(0) as usize)
        .take(limit.map_or(usize::MAX, |value| value as usize))
        .collect())
}

/// `limit` or `skip`: an integer from 0 to `i32::MAX`, or absent.
fn parse_page(args: &Args, name: &str) -> Result<Option<i32>, ToolError> {
    args.get(name)
        .map(|value| {
            value
                .as_i64()
                .and_then(|number| i32::try_from(number).ok())
                .filter(|number| *number >= 0)
                .ok_or_else(|| {
                    ToolError::InvalidParams(format!(
                        "'{name}' must be an integer from 0 to {}",
                        i32::MAX
                    ))
                })
        })
        .transpose()
}

async fn search(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let query = args.required_str("query")?;
    let role = args.opt_str("role");
    let limit = parse_page(&args, "limit")?;
    let skip = parse_page(&args, "skip")?;

    let mut service = ctx.terraphim_service().await?;
    let config_state = ctx.require_config_state()?;

    // An explicit role always wins. Otherwise auto-route on the query and
    // prepend an explainability line so clients can see the decision.
    let (role_name, auto) = if let Some(role) = role {
        (RoleName::from(role), None)
    } else {
        let config_snapshot = config_state.config.lock().await.clone();
        let selected = config_state.get_selected_role().await;
        let selected = config_snapshot
            .roles
            .contains_key(&selected)
            .then_some(selected);
        let route_ctx = terraphim_service::auto_route::AutoRouteContext::from_env(selected);
        let result = terraphim_service::auto_route::auto_select_role(
            &query,
            &config_snapshot,
            config_state,
            &route_ctx,
        )
        .await;
        (result.role.clone(), Some(result))
    };

    match search_role_documents(ctx, &mut service, &query, &role_name, limit, skip).await {
        Ok(documents) => {
            let mut contents = Vec::new();
            if let Some(route) = &auto {
                contents.push(Content::text(format!(
                    "[auto-route] picked role \"{}\" (score={}, candidates={}); pass role parameter to override",
                    route.role.as_str(),
                    route.score,
                    route.candidates.len(),
                )));
            }
            contents.push(Content::text(format!(
                "Found {} documents matching your query.",
                documents.len()
            )));
            let shown = limit.map_or(documents.len(), |value| value as usize);
            contents.extend(documents.iter().take(shown).map(document_content));
            Ok(ToolOutput::success(contents))
        }
        Err(e) => Ok(ToolOutput::error_text(format!("Search failed: {e}"))),
    }
}

async fn update_config(args: Value, ctx: &ToolContext) -> ToolResult {
    let config_str = Args::new(args).required_str("config_str")?;
    let config_state = ctx.require_config_state()?;
    match serde_json::from_str::<Config>(&config_str) {
        Ok(new_config) => {
            // Lock order is config then index, as in every other tool.
            let mut current = config_state.config.lock().await;
            *current = new_config;
            *ctx.autocomplete.write().await = AutocompleteState::default();
            Ok(ToolOutput::success(vec![Content::text(
                "Configuration updated successfully",
            )]))
        }
        Err(e) => Ok(ToolOutput::error_text(format!(
            "Invalid configuration JSON: {e}"
        ))),
    }
}

/// Why a role cannot back a knowledge-graph tool, if it cannot. `feature`
/// names the tool in the message ("Autocomplete", "Graph connectivity check").
async fn kg_role_problem(
    ctx: &ToolContext,
    role_name: &RoleName,
    feature: &str,
) -> Result<Option<String>, ToolError> {
    let config_state = ctx.require_config_state()?;
    let Some(role) = config_state.get_role(role_name).await else {
        return Ok(Some(format!(
            "Role '{}' not found in configuration. Available roles: {:?}",
            role_name,
            config_state.roles.keys().collect::<Vec<_>>()
        )));
    };
    if role.relevance_function != RelevanceFunction::TerraphimGraph {
        return Ok(Some(format!(
            "Role '{}' does not use knowledge graph ranking (TerraphimGraph). {} is only available for roles with knowledge graph-based ranking. Current relevance function: {:?}",
            role_name, feature, role.relevance_function
        )));
    }
    let kg_is_configured = role
        .kg
        .as_ref()
        .is_some_and(|kg| kg.automata_path.is_some() || kg.knowledge_graph_local.is_some());
    if !kg_is_configured {
        return Ok(Some(format!(
            "Role '{}' does not have a properly configured knowledge graph. {} requires a role with defined automata_path or local knowledge graph.",
            role_name, feature
        )));
    }
    Ok(None)
}

fn no_thesaurus(role_name: &RoleName) -> ToolOutput {
    ToolOutput::error_text(format!(
        "No thesaurus data available for role '{role_name}'. Please ensure the role has a properly configured and loaded knowledge graph."
    ))
}

fn thesaurus_load_failed(role_name: &RoleName, e: impl std::fmt::Display) -> ToolOutput {
    ToolOutput::error_text(format!(
        "Failed to load thesaurus for role '{role_name}': {e}. Please ensure the role has a valid knowledge graph configuration."
    ))
}

async fn build_autocomplete_index(args: Value, ctx: &ToolContext) -> ToolResult {
    let role_name = ctx
        .role_or_selected(Args::new(args).opt_str("role"))
        .await?;
    if let Some(problem) = kg_role_problem(ctx, &role_name, "Autocomplete").await? {
        return Ok(ToolOutput::error_text(problem));
    }
    let config_state = ctx.require_config_state()?;
    let role_config = config_state.get_role(&role_name).await;

    let mut service = ctx.terraphim_service().await?;
    let thesaurus = match service.ensure_thesaurus_loaded(&role_name).await {
        Ok(thesaurus) => thesaurus,
        Err(e) => {
            return Ok(ToolOutput::error_text(format!(
                "Failed to load thesaurus for role '{role_name}': {e}. Please ensure the role has a valid knowledge graph configuration with accessible automata_path."
            )));
        }
    };
    if thesaurus.is_empty() {
        return Ok(no_thesaurus(&role_name));
    }
    let term_count = thesaurus.len();
    let index = match terraphim_automata::build_autocomplete_index(
        thesaurus,
        Some(AutocompleteConfig::default()),
    ) {
        Ok(index) => Arc::new(index),
        Err(e) => {
            return Ok(ToolOutput::error_text(format!(
                "Failed to build autocomplete index: {e}"
            )));
        }
    };
    let config = config_state.config.lock().await;
    let Some(role_config) = role_config.filter(|role| config.roles.get(&role_name) == Some(role))
    else {
        return Ok(ToolOutput::error_text(
            "Role configuration changed while building the index; rebuild it",
        ));
    };
    let mut state = ctx.autocomplete.write().await;
    state
        .roles
        .insert(role_name.clone(), (role_config, Arc::clone(&index)));
    state.active = Some(index);
    Ok(ToolOutput::success(vec![Content::text(format!(
        "Autocomplete index built successfully with {term_count} terms for role '{role_name}'"
    ))]))
}

/// The index built for a role, only while that role's configuration is unchanged.
async fn role_autocomplete_index(
    ctx: &ToolContext,
    role: Option<String>,
) -> Result<Result<(RoleName, Arc<AutocompleteIndex>), ToolOutput>, ToolError> {
    // Lock order is config then index, also used by update and build, so a
    // request sees one coherent role snapshot rather than another role's cache.
    let config = ctx.require_config_state()?.config.lock().await;
    let name = role.map_or_else(|| config.selected_role.clone(), RoleName::from);
    let Some(role) = config.roles.get(&name) else {
        return Ok(Err(ToolOutput::error_text(format!(
            "Role '{name}' not found in configuration"
        ))));
    };
    let state = ctx.autocomplete.read().await;
    Ok(match state.roles.get(&name) {
        Some((built_role, index)) if built_role == role => Ok((name, Arc::clone(index))),
        _ => Err(ToolOutput::error_text(format!(
            "Autocomplete index not built for role '{name}'. Run 'build_autocomplete_index' for this role first."
        ))),
    })
}

async fn autocomplete_terms(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let query = args.required_str("query")?;
    let max_results = args.opt_usize("limit").unwrap_or(10);
    let index = match role_autocomplete_index(ctx, args.opt_str("role")).await? {
        Ok((_, index)) => index,
        Err(output) => return Ok(output),
    };
    let mut combined = prefix_fuzzy_suggestions(&index, &query, max_results);
    // Graph-embedding style expansion: add synonyms sharing a matched concept id.
    if combined.len() < max_results {
        let mut seen_terms: HashSet<_> = combined
            .iter()
            .map(|r| (NormalizedTermValue::from(r.term.as_str()), r.id))
            .collect();
        let concept_ids: HashSet<u64> = combined.iter().map(|r| r.id).collect();
        let mut candidates: Vec<AutocompleteResult> =
            terraphim_automata::autocomplete_helpers::iter_metadata(&index)
                .filter(|(_, meta)| {
                    concept_ids.contains(&meta.id)
                        && !seen_terms.contains(&(
                            NormalizedTermValue::from(meta.original_term.as_str()),
                            meta.id,
                        ))
                })
                .map(|(_, meta)| AutocompleteResult {
                    term: meta.original_term.clone(),
                    normalized_term: meta.normalized_term.clone(),
                    id: meta.id,
                    url: meta.url.clone(),
                    score: 0.0,
                })
                .collect();
        // Prefer shorter terms, in a stable order.
        candidates.sort_by(|a, b| {
            a.term
                .len()
                .cmp(&b.term.len())
                .then_with(|| a.term.cmp(&b.term))
        });
        for candidate in candidates {
            if combined.len() >= max_results {
                break;
            }
            if seen_terms.insert((
                NormalizedTermValue::from(candidate.term.as_str()),
                candidate.id,
            )) {
                combined.push(candidate);
            }
        }
    }
    let mut contents = vec![Content::text(format!(
        "Found {} suggestions",
        combined.len()
    ))];
    contents.extend(
        combined
            .into_iter()
            .take(max_results)
            .map(|r| Content::text(r.term)),
    );
    Ok(ToolOutput::success(contents))
}

async fn autocomplete_with_snippets(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let query = args.required_str("query")?;
    let max_results = args.opt_usize("limit").unwrap_or(10);
    let (role_name, index) = match role_autocomplete_index(ctx, args.opt_str("role")).await? {
        Ok(found) => found,
        Err(output) => return Ok(output),
    };
    let results = prefix_fuzzy_suggestions(&index, &query, max_results);
    // A snippet is the first matching document's stub, description or body excerpt.
    let mut service = ctx.terraphim_service().await?;
    let mut contents = vec![Content::text(format!(
        "Found {} suggestions",
        results.len()
    ))];
    for result in results.into_iter().take(max_results) {
        let snippet = match search_role_documents(
            ctx,
            &mut service,
            &result.term,
            &role_name,
            Some(1),
            Some(0),
        )
        .await
        {
            Ok(documents) => documents
                .first()
                .map(|d| {
                    d.stub
                        .clone()
                        .or_else(|| d.description.clone())
                        .unwrap_or_else(|| d.body.chars().take(160).collect())
                })
                .unwrap_or_default(),
            Err(_) => String::new(),
        };
        contents.push(Content::text(if snippet.is_empty() {
            result.term
        } else {
            format!("{} — {}", result.term, snippet)
        }));
    }
    Ok(ToolOutput::success(contents))
}

/// Load the role's thesaurus, or the error output the MCP server returned.
async fn role_thesaurus(
    ctx: &ToolContext,
    service: &mut TerraphimService,
    role: Option<String>,
) -> Result<Result<(RoleName, Thesaurus), ToolOutput>, ToolError> {
    let role_name = ctx.role_or_selected(role).await?;
    Ok(match service.ensure_thesaurus_loaded(&role_name).await {
        Ok(thesaurus) if thesaurus.is_empty() => Err(no_thesaurus(&role_name)),
        Ok(thesaurus) => Ok((role_name, thesaurus)),
        Err(e) => Err(thesaurus_load_failed(&role_name, e)),
    })
}

async fn find_matches_in_text(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let text = args.required_str("text")?;
    let return_positions = args.opt_bool("return_positions").unwrap_or(false);
    let (role_name, thesaurus) = match role_thesaurus(
        ctx,
        &mut ctx.terraphim_service().await?,
        args.opt_str("role"),
    )
    .await?
    {
        Ok(found) => found,
        Err(output) => return Ok(output),
    };
    match find_matches(&text, &thesaurus, return_positions) {
        Ok(matches) => {
            let mut contents = vec![Content::text(format!(
                "Found {} term matches in text for role '{}'",
                matches.len(),
                role_name
            ))];
            contents.extend(matches.iter().map(|matched| {
                Content::text(match (return_positions, matched.pos) {
                    (true, Some((start, end))) => {
                        format!("• {} (pos: {}-{})", matched.term, start, end)
                    }
                    (true, None) => format!("• {} (no position)", matched.term),
                    (false, _) => format!("• {}", matched.term),
                })
            }));
            Ok(ToolOutput::success(contents))
        }
        Err(e) => Ok(ToolOutput::error_text(format!("Find matches failed: {e}"))),
    }
}

async fn replace_matches(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let text = args.required_str("text")?;
    let role = args.opt_str("role");
    let link_type = args.required_str("link_type")?;
    // The server built the service before checking the link type (lib.rs:1377-1400).
    let mut service = ctx.terraphim_service().await?;
    let link_type_enum = match link_type.to_lowercase().as_str() {
        "wiki" | "wikilinks" => terraphim_hooks::LinkType::WikiLinks,
        "html" | "htmllinks" => terraphim_hooks::LinkType::HTMLLinks,
        "markdown" | "md" => terraphim_hooks::LinkType::MarkdownLinks,
        "plain" | "plaintext" => terraphim_hooks::LinkType::PlainText,
        _ => {
            return Ok(ToolOutput::error_text(format!(
                "Invalid link type '{link_type}'. Supported types: wiki, html, markdown, plain"
            )));
        }
    };
    let (role_name, thesaurus) = match role_thesaurus(ctx, &mut service, role).await? {
        Ok(found) => found,
        Err(output) => return Ok(output),
    };
    let replacement =
        terraphim_hooks::ReplacementService::new(thesaurus).with_link_type(link_type_enum);
    match replacement.replace(&text) {
        Ok(hook_result) => Ok(ToolOutput::success(vec![
            Content::text(format!(
                "Replaced {} term(s) for role '{}' using {} format",
                hook_result.replacements, role_name, link_type
            )),
            Content::text(hook_result.result),
        ])),
        Err(e) => Ok(ToolOutput::error_text(format!(
            "Replace matches failed: {e}"
        ))),
    }
}

async fn extract_paragraphs(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let text = args.required_str("text")?;
    let include_term = args.opt_bool("include_term").unwrap_or(true);
    let (role_name, thesaurus) = match role_thesaurus(
        ctx,
        &mut ctx.terraphim_service().await?,
        args.opt_str("role"),
    )
    .await?
    {
        Ok(found) => found,
        Err(output) => return Ok(output),
    };
    match extract_paragraphs_from_automata(&text, &thesaurus, include_term) {
        Ok(paragraphs) => {
            let mut contents = vec![Content::text(format!(
                "Extracted {} paragraphs containing matched terms for role '{}'",
                paragraphs.len(),
                role_name
            ))];
            for (idx, (matched, paragraph)) in paragraphs.iter().enumerate() {
                contents.push(Content::text(format!(
                    "Match {}: {}",
                    idx + 1,
                    matched.term
                )));
                contents.push(Content::text(format!("Paragraph: {paragraph}")));
                contents.push(Content::text("---"));
            }
            Ok(ToolOutput::success(contents))
        }
        Err(e) => Ok(ToolOutput::error_text(format!(
            "Extract paragraphs failed: {e}"
        ))),
    }
}

async fn load_thesaurus(args: Value, _ctx: &ToolContext) -> ToolResult {
    let automata_path = Args::new(args).required_str("automata_path")?;
    let path = if automata_path.starts_with("http://") || automata_path.starts_with("https://") {
        terraphim_automata::AutomataPath::from_remote(&automata_path)
            .map_err(dispatcher_internal)?
    } else {
        terraphim_automata::AutomataPath::from_local(&automata_path)
    };
    match terraphim_automata::load_thesaurus(&path).await {
        Ok(thesaurus) => {
            let mut contents = vec![Content::text(format!(
                "Successfully loaded thesaurus from '{}' with {} terms",
                automata_path,
                thesaurus.len()
            ))];
            contents.extend(thesaurus_preview(&thesaurus));
            Ok(ToolOutput::success(contents))
        }
        Err(e) => Ok(ToolOutput::error_text(format!(
            "Load thesaurus failed: {e}"
        ))),
    }
}

async fn is_all_terms_connected_by_path(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let text = args.required_str("text")?;
    let role_name = ctx.role_or_selected(args.opt_str("role")).await?;
    if let Some(problem) = kg_role_problem(ctx, &role_name, "Graph connectivity check").await? {
        return Ok(ToolOutput::error_text(problem));
    }
    let config_state = ctx.require_config_state()?;
    let Some(rolegraph_sync) = config_state.roles.get(&role_name) else {
        return Ok(ToolOutput::error_text(format!(
            "RoleGraph not loaded for role '{}'. The role may not have been initialized with a knowledge graph. Available loaded roles: {:?}",
            role_name,
            config_state.roles.keys().collect::<Vec<_>>()
        )));
    };
    let rolegraph = rolegraph_sync.lock().await;
    let matched_terms = rolegraph.find_matching_node_ids(&text);
    if matched_terms.is_empty() {
        return Ok(ToolOutput::success(vec![Content::text(format!(
            "No terms from role '{role_name}' knowledge graph found in the provided text. Cannot check graph connectivity."
        ))]));
    }
    let is_connected = rolegraph.is_all_terms_connected_by_path(&text);
    let term_names: Vec<String> = matched_terms
        .iter()
        .filter_map(|node_id| {
            rolegraph
                .ac_reverse_nterm
                .get(node_id)
                .map(ToString::to_string)
        })
        .collect();
    let verdict = if is_connected {
        "All matched terms are connected by a single path in the knowledge graph, indicating semantic coherence."
    } else {
        "The matched terms are NOT all connected by a single path. This may indicate:\n\
         - The text spans multiple unrelated concepts\n\
         - Some terms are isolated in the knowledge graph\n\
         - The knowledge graph may need additional edges"
    };
    Ok(ToolOutput::success(vec![
        Content::text(format!(
            "Graph Connectivity Result for role '{}':\n\
             - Connected: {}\n\
             - Matched terms count: {}\n\
             - Matched terms: {:?}",
            role_name,
            is_connected,
            matched_terms.len(),
            term_names
        )),
        Content::text(verdict),
    ]))
}

fn role_text_schema(
    text_description: &str,
    role_description: &str,
) -> serde_json::Map<String, Value> {
    let mut properties = serde_json::Map::new();
    properties.insert(
        "text".to_owned(),
        json!({ "type": "string", "description": text_description }),
    );
    properties.insert(
        "role".to_owned(),
        json!({ "type": "string", "description": role_description }),
    );
    properties
}

pub(crate) fn search_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "search",
            "Search Knowledge Graph",
            "Search documents in the selected role. Exact authored KG concepts expand to their synonyms; compound queries retain their existing semantics. Pagination applies after deduplication.",
            json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "The search query"
                    },
                    "role": {
                        "type": "string",
                        "description": "Optional role to filter by"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of deduplicated results to return",
                        "minimum": 0,
                        "maximum": 2147483647
                    },
                    "skip": {
                        "type": "integer",
                        "description": "Number of deduplicated results to skip",
                        "minimum": 0,
                        "maximum": 2147483647
                    }
                },
                "required": ["query"]
            }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::DOCUMENTS_SEARCH,
        ),
        search
    )
}

pub(crate) fn update_config_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "update_config_tool",
            "Update Configuration",
            "Update the Terraphim configuration",
            json!({
                "type": "object",
                "properties": {
                    "config_str": {
                        "type": "string",
                        "description": "JSON configuration string"
                    }
                },
                "required": ["config_str"]
            }),
            ToolAnnotations {
                read_only: false,
                destructive: true,
                idempotent: true,
                open_world: false,
            },
            capability::CONFIG_WRITE,
        ),
        update_config
    )
}

pub(crate) fn build_autocomplete_index_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "build_autocomplete_index",
            "Build Autocomplete Index",
            "Build FST-based autocomplete index from role's knowledge graph. Only available for roles with TerraphimGraph relevance function and configured knowledge graph.",
            json!({
                "type": "object",
                "properties": {
                    "role": {
                        "type": "string",
                        "description": "Optional role name to build autocomplete index for. If not provided, uses the currently selected role."
                    }
                },
                "required": []
            }),
            ToolAnnotations {
                read_only: false,
                destructive: false,
                idempotent: true,
                open_world: true,
            },
            capability::KG_WRITE,
        ),
        build_autocomplete_index
    )
}

pub(crate) fn autocomplete_terms_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "autocomplete_terms",
            "Autocomplete Terms",
            "Autocomplete terms using FST prefix + fuzzy fallback",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Prefix or term for suggestions" },
                    "limit": { "type": "integer", "description": "Max suggestions (default 10)" },
                    "role": { "type": "string", "description": "Optional role name to use for autocomplete. If not provided, uses the currently selected role." }
                },
                "required": ["query"]
            }),
            ToolAnnotations::READ_ONLY_CLOSED,
            capability::KG_READ,
        ),
        autocomplete_terms
    )
}

pub(crate) fn autocomplete_with_snippets_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "autocomplete_with_snippets",
            "Autocomplete With Snippets",
            "Autocomplete and return short snippets from matching documents",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Prefix or term for suggestions with snippets" },
                    "limit": { "type": "integer", "description": "Max suggestions (default 10)" },
                    "role": { "type": "string", "description": "Optional role name to use for autocomplete. If not provided, uses the currently selected role." }
                },
                "required": ["query"]
            }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::DOCUMENTS_SEARCH,
        ),
        autocomplete_with_snippets
    )
}

pub(crate) fn find_matches_tool() -> BuiltinTool {
    let mut properties = role_text_schema("The text to search in", "Optional role to filter by");
    properties.insert(
        "return_positions".to_owned(),
        json!({ "type": "boolean", "description": "Whether to return positions (default: false)" }),
    );
    builtin!(
        ToolSpec::new(
            "find_matches",
            "Find Matches",
            "Find all term matches in text using Aho-Corasick algorithm",
            json!({ "type": "object", "properties": properties, "required": ["text"] }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::KG_READ,
        ),
        find_matches_in_text
    )
}

pub(crate) fn replace_matches_tool() -> BuiltinTool {
    let mut properties =
        role_text_schema("The text to replace terms in", "Optional role to filter by");
    properties.insert(
        "link_type".to_owned(),
        json!({ "type": "string", "description": "The type of link to use (wiki, html, markdown)" }),
    );
    builtin!(
        ToolSpec::new(
            "replace_matches",
            "Replace Matches",
            "Replace matched terms in text with links using specified format",
            json!({ "type": "object", "properties": properties, "required": ["text", "link_type"] }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::KG_READ,
        ),
        replace_matches
    )
}

pub(crate) fn extract_paragraphs_from_automata_tool() -> BuiltinTool {
    let mut properties = role_text_schema(
        "The text to extract paragraphs from",
        "Optional role to filter by",
    );
    properties.insert(
        "include_term".to_owned(),
        json!({ "type": "boolean", "description": "Whether to include the matched term in the paragraph (default: true)" }),
    );
    builtin!(
        ToolSpec::new(
            "extract_paragraphs_from_automata",
            "Extract Paragraphs",
            "Extract paragraphs containing matched terms from text",
            json!({ "type": "object", "properties": properties, "required": ["text"] }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::KG_READ,
        ),
        extract_paragraphs
    )
}

pub(crate) fn load_thesaurus_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "load_thesaurus",
            "Load Thesaurus",
            "Load thesaurus from a local file or remote URL",
            json!({
                "type": "object",
                "properties": {
                    "automata_path": { "type": "string", "description": "The path to the automata file (local or remote URL)" }
                },
                "required": ["automata_path"]
            }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::NET_FETCH,
        ),
        load_thesaurus
    )
}

pub(crate) fn is_all_terms_connected_by_path_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "is_all_terms_connected_by_path",
            "Check Terms Connectivity",
            "Check if all matched terms in text can be connected by a single path in the knowledge graph",
            json!({
                "type": "object",
                "properties": role_text_schema(
                    "The text to check for term connectivity",
                    "Optional role to use for thesaurus and graph",
                ),
                "required": ["text"]
            }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::KG_READ,
        ),
        is_all_terms_connected_by_path
    )
}
