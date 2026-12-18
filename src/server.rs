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
    client: ClientSocket,
}

/// Full semantic-token stream for `doc` (syntax pass + AST classification).
fn semantic_tokens_for<'a>(st: &'a State, doc: &'a Document) -> Vec<lsp_types::SemanticToken> {
    let analysis = doc.analysis(&st.stdlib);
    let syntax = crate::parse::syntax_tokens(&doc.tree, &doc.text());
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
        Self {
            state: Arc::new(RwLock::new(State::new(stdlib))),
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
        let url = params.text_document.uri;
        let text = params.text_document.text;
        // Echo the client's own document version. Strict clients (Helix)
        // discard a publishDiagnostics whose `version` does not equal the
        // version they track for the document; mcld's internal reparse
        // counter is unrelated to the client's, so publishing it makes such
        // clients drop every notification.
        let client_version = params.text_document.version;
        let client = self.client.clone();
        tokio::spawn(async move {
            let path = crate::parse::document_path(&url);
            let document = Document::new(url.clone(), path, &text);
            state.write().await.docs.insert(url.clone(), document);
            let st = state.read().await;
            let doc = st.docs.get(&url).expect("doc just inserted");
            let diagnostics = crate::lints::compute(doc, &st.stdlib, &st.root);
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
        let url = params.text_document.uri;
        // Echo the client's document version (see did_open): the version in
        // the notification is the one the client will compare against.
        let client_version = params.text_document.version;
        let changes = params.content_changes;
        let client = self.client.clone();
        tokio::spawn(async move {
            let mut st = state.write().await;
            let Some(doc) = st.docs.get_mut(&url) else {
                return;
            };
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
            let url = url.clone();
            drop(st);
            let st = state.read().await;
            let Some(doc) = st.docs.get(&url) else { return };
            if doc.version != version {
                return; // superseded by a newer edit
            }
            let diagnostics = crate::lints::compute(doc, &st.stdlib, &st.root);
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
        let state = self.state.clone();
        let url = params.text_document.uri;
        let client = self.client.clone();
        tokio::spawn(async move {
            state.write().await.docs.remove(&url);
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
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&uri) else {
                return Ok(None);
            };
            let ctx = CompletionContext::new(&st, doc, position);
            let items = ctx.provide();
            Ok(Some(lsp_types::CompletionResponse::Array(items)))
        })
    }

    fn hover(
        &mut self,
        params: lsp_types::HoverParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::Hover>, Self::Error>> {
        let state = self.state.clone();
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&uri) else {
                return Ok(None);
            };
            let result = hover::hover(&st.stdlib, doc, position);
            Ok(result)
        })
    }

    fn definition(
        &mut self,
        params: lsp_types::GotoDefinitionParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::GotoDefinitionResponse>, Self::Error>> {
        let state = self.state.clone();
        let pos_params = params.text_document_position_params;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&pos_params.text_document.uri) else {
                return Ok(None);
            };
            let result = crate::goto::goto_definition(&st.stdlib, doc, pos_params.position);
            Ok(result.map(|l| l.into()))
        })
    }

    fn references(
        &mut self,
        params: lsp_types::ReferenceParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::Location>>, Self::Error>> {
        let state = self.state.clone();
        let pos_params = params.text_document_position;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&pos_params.text_document.uri) else {
                return Ok(None);
            };
            let locs = crate::goto::goto_references(&st.stdlib, doc, pos_params.position);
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
        let text_document = params.text_document;
        let range = params.range;
        let context = params.context;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&text_document.uri) else {
                return Ok(None);
            };
            let cursor_byte = crate::positions::position_to_byte(&doc.rope, range.start);
            let ctx = crate::code_actions::Context {
                diagnostics: &context.diagnostics,
                only: context.only.as_deref(),
                cursor_byte,
            };
            let actions = crate::code_actions::compute_with(doc, &st.stdlib, Some(&ctx));
            let result = crate::code_actions::to_lsp_actions(doc, actions);
            Ok(Some(result))
        })
    }

    fn document_symbol(
        &mut self,
        params: lsp_types::DocumentSymbolParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::DocumentSymbolResponse>, Self::Error>> {
        let state = self.state.clone();
        let uri = params.text_document.uri;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&uri) else {
                return Ok(None);
            };
            let symbols = crate::document_symbols::build_document_symbols(&doc.ast, &doc.rope);
            Ok(Some(lsp_types::DocumentSymbolResponse::Nested(symbols)))
        })
    }

    fn symbol(
        &mut self,
        params: lsp_types::WorkspaceSymbolParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::WorkspaceSymbolResponse>, Self::Error>> {
        let state = self.state.clone();
        let query = params.query;
        Box::pin(async move {
            let st = state.read().await;
            let symbols = crate::workspace_symbols::build_workspace_symbols(
                &query,
                &st.docs,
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
        let uri = params.text_document.uri;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&uri) else {
                return Ok(None);
            };
            let tokens = semantic_tokens_for(&st, doc);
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
        let uri = params.text_document.uri;
        let range = params.range;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&uri) else {
                return Ok(None);
            };
            let all_tokens = semantic_tokens_for(&st, doc);
            let filtered = crate::semantic_tokens::filter_range(
                &all_tokens,
                range.start.line,
                range.start.character,
                range.end.line,
                range.end.character,
            );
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
        let pos_params = params.text_document_position_params;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&pos_params.text_document.uri) else {
                return Ok(None);
            };
            let result =
                crate::signature_help::signature_help(&st.stdlib, doc, pos_params.position);
            Ok(result)
        })
    }

    fn rename(
        &mut self,
        params: lsp_types::RenameParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::WorkspaceEdit>, Self::Error>> {
        let state = self.state.clone();
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let new_name = params.new_name;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&uri) else {
                return Ok(None);
            };
            Ok(crate::rename::rename(&st.stdlib, doc, position, &new_name))
        })
    }

    fn prepare_rename(
        &mut self,
        params: lsp_types::TextDocumentPositionParams,
    ) -> BoxFuture<'static, Result<Option<lsp_types::PrepareRenameResponse>, Self::Error>> {
        let state = self.state.clone();
        let uri = params.text_document.uri;
        let position = params.position;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&uri) else {
                return Ok(None);
            };
            Ok(crate::rename::prepare_rename(&st.stdlib, doc, position)
                .map(|range| lsp_types::PrepareRenameResponse::Range(range)))
        })
    }

    fn document_highlight(
        &mut self,
        params: lsp_types::DocumentHighlightParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::DocumentHighlight>>, Self::Error>> {
        let state = self.state.clone();
        let pos_params = params.text_document_position_params;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&pos_params.text_document.uri) else {
                return Ok(None);
            };
            Ok(crate::highlight::document_highlight(
                &st.stdlib,
                doc,
                pos_params.position,
            ))
        })
    }

    fn folding_range(
        &mut self,
        params: lsp_types::FoldingRangeParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::FoldingRange>>, Self::Error>> {
        let state = self.state.clone();
        let uri = params.text_document.uri;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&uri) else {
                return Ok(None);
            };
            Ok(Some(crate::folding::folding_ranges(doc)))
        })
    }

    fn selection_range(
        &mut self,
        params: lsp_types::SelectionRangeParams,
    ) -> BoxFuture<'static, Result<Option<Vec<lsp_types::SelectionRange>>, Self::Error>> {
        let state = self.state.clone();
        let uri = params.text_document.uri;
        let positions = params.positions;
        Box::pin(async move {
            let st = state.read().await;
            let Some(doc) = st.docs.get(&uri) else {
                return Ok(None);
            };
            Ok(Some(crate::selection_range::selection_ranges(
                doc, &positions,
            )))
        })
    }
}
