//! `Backend`: async-lsp `LanguageServer` implementation.
//! Notification handlers return `ControlFlow` and spawn async work onto the
//! tokio runtime; request handlers return boxed async futures.

use std::ops::ControlFlow;
use std::sync::Arc;

use async_lsp::lsp_types::{self as lsp_types, notification, request};
use async_lsp::{ClientSocket, LanguageServer};
use futures::future::BoxFuture;
use tokio::sync::RwLock;

use crate::complete::CompletionContext;
use crate::document::Document;
use crate::hover;
use crate::semantic_tokens_legend;
use crate::state::State;
use crate::stdlib::StdlibIndex;

pub struct Backend {
    state: Arc<RwLock<State>>,
    /// Same registry as `state.docs`, kept here so notification handlers can
    /// register/unregister documents without awaiting (see `state::Docs`).
    docs: Arc<crate::state::Docs>,
    client: ClientSocket,
}

/// Full semantic-token stream for `doc` (syntax pass + AST classification).
fn semantic_tokens_for<'a>(st: &'a State, doc: &'a Document) -> Vec<lsp_types::SemanticToken> {
    let analysis = doc.analysis(&st.stdlib);
    tracing::debug!(
        doc_version = doc.version,
        definitions = analysis.definitions().len(),
        uses = analysis.uses().len(),
        imported_modules = analysis.imported_modules().len(),
        "token inputs"
    );
    let syntax = crate::parse::syntax_tokens(&doc.tree, &doc.text());
    tracing::debug!(
        syntax_tokens = syntax.len(),
        syntax_keywords = syntax
            .iter()
            .filter(|t| t.kind == crate::parse::SyntaxTokenKind::Keyword)
            .count(),
        syntax_comments = syntax
            .iter()
            .filter(|t| t.kind == crate::parse::SyntaxTokenKind::Comment)
            .count(),
        "cst syntax pass"
    );
    crate::semantic_tokens::build_semantic_tokens(
        &doc.ast,
        &doc.text(),
        &st.stdlib,
        &analysis,
        &syntax,
    )
}

impl Backend {
    pub fn new(stdlib: StdlibIndex, client: ClientSocket) -> Self {
        let docs = Arc::new(crate::state::Docs::default());
        Self {
            state: Arc::new(RwLock::new(State::new(stdlib))),
            docs,
            client,
        }
    }
}

impl LanguageServer for Backend {
    type Error = async_lsp::ResponseError;
    type NotifyResult = ControlFlow<async_lsp::Result<()>>;

    // `InitializeParams::root_uri` is deprecated but still the only signal
    // from clients that do not send workspace folders.
    #[allow(deprecated)]
    fn initialize(
        &mut self,
        params: lsp_types::InitializeParams,
    ) -> BoxFuture<'static, Result<lsp_types::InitializeResult, Self::Error>> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut st = state.write().await;
            let mut roots: Vec<std::path::PathBuf> = Vec::new();
            if let Some(folders) = &params.workspace_folders {
                for folder in folders {
                    if let Ok(p) = folder.uri.to_file_path() {
                        roots.push(p);
                    }
                }
                if let Some(folder) = folders.first() {
                    st.root = folder.uri.to_file_path().ok();
                }
            } else if let Some(root_uri) = &params.root_uri {
                if let Ok(p) = root_uri.to_file_path() {
                    st.root = Some(p.clone());
                    roots.push(p);
                }
            }
            if !roots.is_empty() {
                st.workspace.set_roots(roots);
            }
            Ok(lsp_types::InitializeResult {
                capabilities: lsp_types::ServerCapabilities {
                    text_document_sync: Some(lsp_types::TextDocumentSyncCapability::Kind(
                        lsp_types::TextDocumentSyncKind::INCREMENTAL,
                    )),
                    completion_provider: Some(lsp_types::CompletionOptions {
                        resolve_provider: Some(false),
                        trigger_characters: Some(vec![
                            ".".into(),
                            "(".into(),
                            "{".into(),
                            ":".into(),
                        ]),
                        ..Default::default()
                    }),
                    hover_provider: Some(lsp_types::HoverProviderCapability::Simple(true)),
                    definition_provider: Some(lsp_types::OneOf::Left(true)),
                    references_provider: Some(lsp_types::OneOf::Left(true)),
                    code_action_provider: Some(lsp_types::CodeActionProviderCapability::Options(
                        lsp_types::CodeActionOptions {
                            code_action_kinds: Some(vec![lsp_types::CodeActionKind::QUICKFIX]),
                            ..Default::default()
                        },
                    )),
                    document_symbol_provider: Some(lsp_types::OneOf::Left(true)),
                    workspace_symbol_provider: Some(lsp_types::OneOf::Left(true)),
                    semantic_tokens_provider: Some(
                        lsp_types::SemanticTokensServerCapabilities::SemanticTokensOptions(
                            lsp_types::SemanticTokensOptions {
                                work_done_progress_options: Default::default(),
                                legend: semantic_tokens_legend::legend(),
                                range: Some(true),
                                full: Some(lsp_types::SemanticTokensFullOptions::Bool(true)),
                                ..Default::default()
                            },
                        ),
                    ),
                    signature_help_provider: Some(lsp_types::SignatureHelpOptions {
                        trigger_characters: Some(vec!["(".into(), ",".into()]),
                        retrigger_characters: Some(vec![")".into()]),
                        work_done_progress_options: Default::default(),
                    }),
                    rename_provider: Some(lsp_types::OneOf::Left(true)),
                    document_highlight_provider: Some(lsp_types::OneOf::Left(true)),
                    folding_range_provider: Some(
                        lsp_types::FoldingRangeProviderCapability::Simple(true),
                    ),
                    selection_range_provider: Some(
                        lsp_types::SelectionRangeProviderCapability::Simple(true),
                    ),
                    ..Default::default()
                },
                server_info: Some(lsp_types::ServerInfo {
                    name: "mcld".to_string(),
                    version: Some("0.1.0".to_string()),
                }),
            })
        })
    }

    fn initialized(&mut self, _params: lsp_types::InitializedParams) -> Self::NotifyResult {
        // bounded workspace scan in the background (never blocks the initialize handshake).
        let state = self.state.clone();
        let client = self.client.clone();
        tokio::spawn(async move {
            state.read().await.workspace.scan();
            let _ = client;
            // Pull diagnostics for opened documents again: imports now
            // resolve against the scanned workspace.
        });
        ControlFlow::Continue(())
    }

    fn did_change_watched_files(
        &mut self,
        params: lsp_types::DidChangeWatchedFilesParams,
    ) -> Self::NotifyResult {
        let state = self.state.clone();
        tokio::spawn(async move {
            let paths: Vec<std::path::PathBuf> = params
                .changes
                .iter()
                .filter_map(|c| c.uri.to_file_path().ok())
                .collect();
            if !paths.is_empty() {
                state.read().await.workspace.invalidate(&paths);
            }
        });
        ControlFlow::Continue(())
    }

    fn shutdown(
        &mut self,
        (): <request::Shutdown as lsp_types::request::Request>::Params,
    ) -> BoxFuture<'static, Result<(), Self::Error>> {
        Box::pin(async move { Ok(()) })
    }

    fn exit(
        &mut self,
        (): <notification::Exit as lsp_types::notification::Notification>::Params,
    ) -> Self::NotifyResult {
        ControlFlow::Continue(())
    }

    fn did_open(&mut self, params: lsp_types::DidOpenTextDocumentParams) -> Self::NotifyResult {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let url = params.text_document.uri;
        let text = params.text_document.text;
        // Echo the client's own document version. Strict clients (Helix)
        // discard a publishDiagnostics whose `version` does not equal the
        // version they track for the document; mcld's internal reparse
        // counter is unrelated to the client's, so publishing it makes such
        // clients drop every notification.
        let client_version = params.text_document.version;
        let client = self.client.clone();
        tracing::info!(
            uri = %url,
            version = client_version,
            bytes = text.len(),
            "didOpen"
        );
        // Build and register the document *synchronously*. A notification
        // handler cannot await, and deferring the insert to a spawned task
        // loses the race against the request that follows it (Mitos asks for
        // semantic tokens microseconds later) — that request would then find
        // no document and answer with no tokens, i.e. no highlighting until
        // the first edit. See `crate::state::Docs`.
        let path = crate::parse::document_path(&url);
        let document = Document::new(url.clone(), path, &text);
        log_document_state(&document, "at-open");
        docs.insert(url.clone(), document);
        tokio::spawn(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&url) else {
                return;
            };
            let doc = shared.read().await;
            log_document_state(&doc, "open-handler");
            let diagnostics = crate::lints::compute(&doc, &st.stdlib, &st.root);
            tracing::debug!(
                uri = %url,
                version = client_version,
                diagnostics = diagnostics.len(),
                codes = %diagnostics
                    .iter()
                    .map(|d| d
                        .code
                        .as_ref()
                        .map(|c| match c {
                                lsp_types::NumberOrString::Number(n) => n.to_string(),
                                lsp_types::NumberOrString::String(s) => s.clone(),
                            })
                        .unwrap_or_else(|| "?".into()))
                    .collect::<Vec<_>>()
                    .join(","),
                "publishDiagnostics"
            );
            let params = lsp_types::PublishDiagnosticsParams {
                uri: url,
                diagnostics,
                version: Some(client_version),
            };
            let _ = client.notify::<notification::PublishDiagnostics>(params);
        });
        ControlFlow::Continue(())
    }

    fn did_change(&mut self, params: lsp_types::DidChangeTextDocumentParams) -> Self::NotifyResult {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let url = params.text_document.uri;
        // Echo the client's document version (see did_open): the version in
        // the notification is the one the client will compare against.
        let client_version = params.text_document.version;
        let changes = params.content_changes;
        let client = self.client.clone();
        tracing::info!(
            uri = %url,
            version = client_version,
            changes = changes.len(),
            "didChange"
        );
        for (i, change) in changes.iter().enumerate() {
            tracing::debug!(
                index = i,
                range = ?change.range,
                text_len = change.text.len(),
                "didChange event"
            );
        }
        tokio::spawn(async move {
            // Lock order is always state -> document (see crate::state::Docs).
            let st = state.read().await;
            let Some(shared) = docs.get(&url) else {
                tracing::warn!(uri = %url, "didChange for an unknown document");
                return;
            };
            let mut doc = shared.write().await;
            let known_before = doc.version;
            for change in changes {
                match change {
                    lsp_types::TextDocumentContentChangeEvent {
                        range: Some(range),
                        text,
                        ..
                    } => {
                        doc.apply_change(range, &text);
                    }
                    lsp_types::TextDocumentContentChangeEvent {
                        range: None, text, ..
                    } => {
                        doc.replace_all(&text);
                    }
                }
            }
            doc.reparse();
            let version = doc.version;
            if version == known_before {
                // A no-op didChange (nothing applied, nothing pending): the
                // document is unchanged, so do not re-publish.
                return;
            }
            tracing::debug!(
                uri = %url,
                doc_version_before = known_before,
                doc_version_after = doc.version,
                "reparsed"
            );
            log_document_state(&doc, "after-change");
            let diagnostics = crate::lints::compute(&doc, &st.stdlib, &st.root);
            tracing::debug!(
                uri = %url,
                version = client_version,
                diagnostics = diagnostics.len(),
                codes = %diagnostics
                    .iter()
                    .map(|d| d
                        .code
                        .as_ref()
                        .map(|c| match c {
                                lsp_types::NumberOrString::Number(n) => n.to_string(),
                                lsp_types::NumberOrString::String(s) => s.clone(),
                            })
                        .unwrap_or_else(|| "?".into()))
                    .collect::<Vec<_>>()
                    .join(","),
                "publishDiagnostics"
            );
            let params = lsp_types::PublishDiagnosticsParams {
                uri: url,
                diagnostics,
                version: Some(client_version),
            };
            let _ = client.notify::<notification::PublishDiagnostics>(params);
        });
        ControlFlow::Continue(())
    }

    fn did_close(&mut self, params: lsp_types::DidCloseTextDocumentParams) -> Self::NotifyResult {
        let url = params.text_document.uri;
        let client = self.client.clone();
        tracing::info!(uri = %url, "didClose");
        // Synchronous, for the same reason as `did_open`: a later
        // `didOpen` of the same file must not find the stale document.
        self.docs.remove(&url);
        tokio::spawn(async move {
            let params = lsp_types::PublishDiagnosticsParams {
                uri: url,
                diagnostics: Vec::new(),
                version: None,
            };
            let _ = client.notify::<notification::PublishDiagnostics>(params);
        });
        ControlFlow::Continue(())
    }

    fn did_save(&mut self, _params: lsp_types::DidSaveTextDocumentParams) -> Self::NotifyResult {
        ControlFlow::Continue(())
    }

    fn did_change_configuration(
        &mut self,
        _params: lsp_types::DidChangeConfigurationParams,
    ) -> Self::NotifyResult {
        ControlFlow::Continue(())
    }

    fn completion(
        &mut self,
        params: lsp_types::CompletionParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::CompletionResponse>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        tracing::info!(uri = %uri, position = ?position, "completion request");
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                tracing::warn!(uri = %uri, "completion for an unknown document");
                return Ok(None);
            };
            let doc = shared.read().await;
            tracing::debug!(
                uri = %uri,
                doc_version = doc.version,
                "completion: document known"
            );
            let ctx = CompletionContext::new(&st, &doc, position);
            let items = ctx.provide();
            tracing::debug!(
                uri = %uri,
                items = items.len(),
                labels = %items
                    .iter()
                    .take(20)
                    .map(|i| i.label.clone())
                    .collect::<Vec<_>>()
                    .join(","),
                "completion items"
            );
            Ok(Some(lsp_types::CompletionResponse::Array(items)))
        })
    }

    fn hover(
        &mut self,
        params: lsp_types::HoverParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::Hover>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;
        tracing::info!(uri = %uri, position = ?position, "hover request");
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                tracing::warn!(uri = %uri, "hover for an unknown document");
                return Ok(None);
            };
            let doc = shared.read().await;
            tracing::debug!(uri = %uri, doc_version = doc.version, "hover: document known");
            let result = hover::hover(&st.stdlib, &doc, position);
            tracing::debug!(
                uri = %uri,
                found = result.is_some(),
                range = ?result.as_ref().and_then(|h| h.range),
                "hover result"
            );
            Ok(result)
        })
    }

    fn definition(
        &mut self,
        params: lsp_types::GotoDefinitionParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::GotoDefinitionResponse>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let pos_params = params.text_document_position_params;
        tracing::info!(
            uri = %pos_params.text_document.uri,
            position = ?pos_params.position,
            "definition request"
        );
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&pos_params.text_document.uri) else {
                tracing::warn!(
                    uri = %pos_params.text_document.uri,
                    "definition for an unknown document"
                );
                return Ok(None);
            };
            let doc = shared.read().await;
            tracing::debug!(
                uri = %pos_params.text_document.uri,
                doc_version = doc.version,
                "definition: document known"
            );
            let result = crate::goto::goto_definition(&st.stdlib, &doc, pos_params.position);
            tracing::debug!(
                found = result.is_some(),
                target = ?result.as_ref().map(|l| l.uri.to_string()),
                "definition result"
            );
            Ok(result.map(|l| l.into()))
        })
    }

    fn references(
        &mut self,
        params: lsp_types::ReferenceParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::Location>>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let pos_params = params.text_document_position;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&pos_params.text_document.uri) else {
                return Ok(None);
            };
            let doc = shared.read().await;
            let locs = crate::goto::goto_references(&st.stdlib, &doc, pos_params.position);
            Ok(Some(locs))
        })
    }

    fn code_action(
        &mut self,
        params: lsp_types::CodeActionParams,
    ) -> BoxFuture<
        'static,
        Result<Option<Vec<async_lsp::lsp_types::CodeActionOrCommand>>, Self::Error>,
    > {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let text_document = params.text_document;
        let range = params.range;
        let context = params.context;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&text_document.uri) else {
                return Ok(None);
            };
            let doc = shared.read().await;
            let cursor_byte = crate::positions::position_to_byte(&doc.rope, range.start);
            let ctx = crate::code_actions::Context {
                diagnostics: &context.diagnostics,
                only: context.only.as_deref(),
                cursor_byte,
            };
            let actions = crate::code_actions::compute_with(&doc, &st.stdlib, Some(&ctx));
            let result = crate::code_actions::to_lsp_actions(&doc, actions);
            Ok(Some(result))
        })
    }

    fn document_symbol(
        &mut self,
        params: lsp_types::DocumentSymbolParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::DocumentSymbolResponse>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read().await;
            let symbols = crate::document_symbols::build_document_symbols(&doc.ast, &doc.rope);
            Ok(Some(lsp_types::DocumentSymbolResponse::Nested(symbols)))
        })
    }

    fn symbol(
        &mut self,
        params: lsp_types::WorkspaceSymbolParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::WorkspaceSymbolResponse>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let query = params.query;
        Box::pin(async move {
            let st = state.read().await;
            // Snapshot the open documents and lock each one: the registry's
            // own lock is never held across an await.
            let open = docs.entries();
            let mut locked: Vec<(lsp_types::Url, tokio::sync::RwLockReadGuard<'_, Document>)> =
                Vec::new();
            for (uri, shared) in &open {
                locked.push((uri.clone(), shared.read().await));
            }
            let borrowed: Vec<(&lsp_types::Url, &Document)> =
                locked.iter().map(|(uri, doc)| (uri, &**doc)).collect();
            let symbols = crate::workspace_symbols::build_workspace_symbols(
                &query,
                &borrowed,
                &st.stdlib,
                &st.workspace,
            );
            Ok(Some(lsp_types::WorkspaceSymbolResponse::Flat(symbols)))
        })
    }

    fn semantic_tokens_full(
        &mut self,
        params: lsp_types::SemanticTokensParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::SemanticTokensResult>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        tracing::info!(uri = %uri, "semanticTokens/full request");
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                tracing::warn!(uri = %uri, "semanticTokens/full for an unknown document");
                return Ok(None);
            };
            let doc = shared.read().await;
            tracing::debug!(uri = %uri, doc_version = doc.version, "semanticTokens/full: document known");
            log_document_state(&doc, "tokens-full");
            let tokens = semantic_tokens_for(&st, &doc);
            tracing::debug!(
                uri = %uri,
                doc_version = doc.version,
                tokens = tokens.len(),
                "semanticTokens/full result"
            );
            log_tokens(&tokens, "full");
            Ok(Some(lsp_types::SemanticTokensResult::Tokens(
                lsp_types::SemanticTokens {
                    result_id: None,
                    data: tokens,
                },
            )))
        })
    }

    fn semantic_tokens_range(
        &mut self,
        params: lsp_types::SemanticTokensRangeParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::SemanticTokensRangeResult>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        let range = params.range;
        tracing::info!(uri = %uri, range = ?range, "semanticTokens/range request");
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                tracing::warn!(uri = %uri, "semanticTokens/range for an unknown document");
                return Ok(None);
            };
            let doc = shared.read().await;
            tracing::debug!(
                uri = %uri,
                doc_version = doc.version,
                "semanticTokens/range: document known"
            );
            let all_tokens = semantic_tokens_for(&st, &doc);
            let filtered = crate::semantic_tokens::filter_range(
                &all_tokens,
                range.start.line,
                range.start.character,
                range.end.line,
                range.end.character,
            );
            tracing::debug!(
                uri = %uri,
                total = all_tokens.len(),
                kept = filtered.len(),
                "semanticTokens/range result"
            );
            log_tokens(&filtered, "range");
            Ok(Some(lsp_types::SemanticTokensRangeResult::Tokens(
                lsp_types::SemanticTokens {
                    result_id: None,
                    data: filtered,
                },
            )))
        })
    }

    fn signature_help(
        &mut self,
        params: lsp_types::SignatureHelpParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::SignatureHelp>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let pos_params = params.text_document_position_params;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&pos_params.text_document.uri) else {
                return Ok(None);
            };
            let doc = shared.read().await;
            let result =
                crate::signature_help::signature_help(&st.stdlib, &doc, pos_params.position);
            Ok(result)
        })
    }

    fn rename(
        &mut self,
        params: lsp_types::RenameParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::WorkspaceEdit>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let new_name = params.new_name;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read().await;
            Ok(crate::rename::rename(&st.stdlib, &doc, position, &new_name))
        })
    }

    fn prepare_rename(
        &mut self,
        params: lsp_types::TextDocumentPositionParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::PrepareRenameResponse>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        let position = params.position;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read().await;
            Ok(crate::rename::prepare_rename(&st.stdlib, &doc, position)
                .map(|range| lsp_types::PrepareRenameResponse::Range(range)))
        })
    }

    fn document_highlight(
        &mut self,
        params: lsp_types::DocumentHighlightParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::DocumentHighlight>>, Self::Error>> {
        let state = self.state.clone();
        let docs = self.docs.clone();
        let pos_params = params.text_document_position_params;
        Box::pin(async move {
            let st = state.read().await;
            let Some(shared) = docs.get(&pos_params.text_document.uri) else {
                return Ok(None);
            };
            let doc = shared.read().await;
            Ok(crate::highlight::document_highlight(
                &st.stdlib,
                &doc,
                pos_params.position,
            ))
        })
    }

    fn folding_range(
        &mut self,
        params: lsp_types::FoldingRangeParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::FoldingRange>>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read().await;
            Ok(Some(crate::folding::folding_ranges(&doc)))
        })
    }

    fn selection_range(
        &mut self,
        params: lsp_types::SelectionRangeParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::SelectionRange>>, Self::Error>> {
        let docs = self.docs.clone();
        let uri = params.text_document.uri;
        let positions = params.positions;
        Box::pin(async move {
            let Some(shared) = docs.get(&uri) else {
                return Ok(None);
            };
            let doc = shared.read().await;
            Ok(Some(crate::selection_range::selection_ranges(
                &doc, &positions,
            )))
        })
    }
}

// ---------------------------------------------------------------------------
// Debug instrumentation (`--debug`): state of a document at a point in time.
// Everything here is `debug`-level, so it costs nothing without the flag.
// ---------------------------------------------------------------------------

/// Log the pieces of document state a feature request depends on: the
/// internal reparse version, the AST shape, the CST-derived comment list
/// and the text length. A semantic-tokens bug that only shows up before
/// the first edit is visible as the difference between the `at-open` and
/// `after-change` lines.
fn log_document_state(doc: &Document, phase: &str) {
    // Cheap census: AST items by kind and the statement mix. The analysis
    // census is logged separately (see `log_analysis_state`), because it
    // needs the stdlib index.
    let mut items = 0usize;
    let mut imports = 0usize;
    let mut slides = 0usize;
    let mut stmts = 0usize;
    let mut plays = 0usize;
    let mut prints = 0usize;
    for item in &doc.ast.items {
        items += 1;
        match item {
            crate::ast::AstItem::Import(_) => imports += 1,
            crate::ast::AstItem::Slide(s) => {
                slides += 1;
                for st in &s.statements {
                    stmts += 1;
                    count_stmt(st, &mut plays, &mut prints);
                }
            }
            crate::ast::AstItem::Statement(st) => {
                stmts += 1;
                count_stmt(st, &mut plays, &mut prints);
            }
        }
    }
    tracing::debug!(
        phase,
        uri = %doc.url,
        doc_version = doc.version,
        bytes = doc.text().len(),
        ast_items = items,
        imports,
        slides,
        stmts,
        plays,
        prints,
        comments = doc.comments.len(),
        doc_comments = doc.comments.iter().filter(|c| c.is_doc).count(),
        cache_hits = doc.cache_stats().hits,
        cache_misses = doc.cache_stats().misses,
        "document state"
    );
}

fn count_stmt(st: &crate::ast::Statement, plays: &mut usize, prints: &mut usize) {
    match st {
        crate::ast::Statement::Play(_) => *plays += 1,
        crate::ast::Statement::Print(_) => *prints += 1,
        _ => {}
    }
}

/// Analysis census: definitions, uses and the resolved imports. Request
/// handlers call this so the log shows what the reply was computed from.
#[allow(dead_code)] // used by the --debug instrumentation //
fn log_analysis_state(doc: &Document, stdlib: &StdlibIndex, phase: &str) {
    let analysis = doc.analysis(stdlib);
    let imports = doc.imports(stdlib);
    tracing::debug!(
        phase,
        doc_version = doc.version,
        definitions = analysis.definitions().len(),
        uses = analysis.uses().len(),
        imported_modules = analysis.imported_modules().len(),
        import_files = imports.iter().filter(|i| i.path.is_some()).count(),
        "analysis state"
    );
}

/// Token census by legend type index, plus the first tokens of the stream
/// (enough to see which token types land where).
fn log_tokens(tokens: &[async_lsp::lsp_types::SemanticToken], kind: &str) {
    let mut by_type = std::collections::BTreeMap::<u32, usize>::new();
    for t in tokens {
        *by_type.entry(t.token_type).or_default() += 1;
    }
    let histogram: String = by_type
        .iter()
        .map(|(k, v)| format!("{k}:{v}"))
        .collect::<Vec<_>>()
        .join(",");
    // Absolute positions of the first few tokens (delta-decoded), so a
    // "tokens only appear after line 1" problem is obvious.
    let positions = crate::semantic_tokens::token_positions(tokens);
    let head: String = positions
        .iter()
        .take(12)
        .map(|(l, c, len)| format!("({l},{c},{len})"))
        .collect::<Vec<_>>()
        .join(" ");
    tracing::debug!(
        kind,
        count = tokens.len(),
        histogram,
        head = %head,
        "semantic token census"
    );
}
