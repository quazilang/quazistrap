// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use super::control_flow::FlowLimits;
use super::*;
use crate::{lexer::Lexer, parser::Parser};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

fn parse(source: &str) -> Program {
    Parser::new(Lexer::new(source).tokenize()).parse().unwrap()
}
fn graphs(source: &str) -> BTreeMap<String, Arc<OwnershipControlFlow>> {
    let program = parse(source);
    let mut analyzer = Analyzer::new();
    let result = analyzer
        .record_ownership_control_flow(&program, &mut || Ok(()))
        .unwrap();
    assert!(analyzer.errors.is_empty(), "{:?}", analyzer.errors);
    result
}
fn reachable(graph: &OwnershipControlFlow, start: usize) -> BTreeSet<usize> {
    let mut result = BTreeSet::new();
    let mut pending = vec![start];
    while let Some(block) = pending.pop() {
        if result.insert(block) {
            pending.extend(graph.blocks[block].terminator.successors());
        }
    }
    result
}
fn statement_block(graph: &OwnershipControlFlow, source: &str, text: &str) -> usize {
    let start = source.find(text).unwrap();
    graph
        .blocks
        .iter()
        .position(|block| {
            block.events.iter().any(
                |event| matches!(event, OwnershipFlowEvent::Statement(span) if span.start == start),
            )
        })
        .unwrap_or_else(|| panic!("missing statement {text}"))
}

/// The block that starts evaluating the expression at `text`: an opaque
/// region containing it or its result identity.
fn expression_block(graph: &OwnershipControlFlow, source: &str, text: &str) -> usize {
    let start = source.find(text).unwrap();
    graph
        .blocks
        .iter()
        .position(|block| {
            block.events.iter().any(|event| match event {
                OwnershipFlowEvent::Evaluate { spans, .. } => spans[0].start == start,
                OwnershipFlowEvent::ExpressionResult { span, .. } => span.start == start,
                _ => false,
            })
        })
        .unwrap_or_else(|| panic!("missing expression {text}"))
}

#[test]
fn source_control_flow_keeps_leaf_generic_and_terminal_statements() {
    let source =
        "fn leaf() void {} fn generic[T](value: T) void {} fn main() void { ret; after(); }";
    let maps = graphs(source);
    assert_eq!(maps.len(), 3);
    let main = &maps["main"];
    let after = statement_block(main, source, "after()");
    assert!(!reachable(main, main.entry).contains(&after));
    let returns = main
        .blocks
        .iter()
        .filter_map(|block| match &block.terminator {
            OwnershipFlowTerminator::Return { exited_scopes, .. } => Some(exited_scopes),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(returns.len(), 1);
    assert_eq!(returns[0].len(), 1);
}

#[test]
fn source_control_flow_else_if_is_only_on_previous_false_path() {
    let source = "fn main() void { if first() { yes(); } else if second() { middle(); } else { no(); } after(); }";
    let maps = graphs(source);
    let graph = &maps["main"];
    let branches = graph
        .blocks
        .iter()
        .enumerate()
        .filter_map(|(id, block)| match &block.terminator {
            OwnershipFlowTerminator::Branch {
                condition: OwnershipBranchCondition::Expression(span),
                then_target,
                else_target,
            } => Some((span.start, id, *then_target, *else_target)),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let first = branches
        .iter()
        .find(|(start, ..)| *start == source.find("first()").unwrap())
        .unwrap();
    let second = branches
        .iter()
        .find(|(start, ..)| *start == source.find("second()").unwrap())
        .unwrap();
    assert!(!reachable(graph, first.2).contains(&second.1));
    assert!(reachable(graph, first.3).contains(&second.1));
    let after = statement_block(graph, source, "after()");
    assert!(reachable(graph, first.2).contains(&after));
    assert!(reachable(graph, second.2).contains(&after));
    assert!(reachable(graph, second.3).contains(&after));
}

#[test]
fn source_control_flow_c_continue_runs_update_and_break_exits_loop_scope() {
    let source = "fn main() void { for var i = 0; i < 3; i++ { if test() { continue; } unsafe { break; } } after(); }";
    let maps = graphs(source);
    let graph = &maps["main"];
    let update = expression_block(graph, source, "i++");
    let continue_block = statement_block(graph, source, "continue;");
    let break_block = statement_block(graph, source, "break;");
    let after = statement_block(graph, source, "after()");
    let OwnershipFlowTerminator::Goto {
        target,
        exited_scopes,
    } = &graph.blocks[continue_block].terminator
    else {
        panic!("continue transfer");
    };
    assert_eq!(*target, update);
    assert_eq!(exited_scopes.len(), 2);
    let OwnershipFlowTerminator::Goto {
        target,
        exited_scopes,
    } = &graph.blocks[break_block].terminator
    else {
        panic!("break transfer");
    };
    assert_eq!(*target, after);
    assert_eq!(exited_scopes.len(), 3);
    assert!(
        exited_scopes
            .iter()
            .any(|scope| graph.scopes[*scope].kind == OwnershipFlowScopeKind::Loop)
    );
}

#[test]
fn source_control_flow_returns_exit_nested_scopes_and_never_reach_join() {
    let source = "fn main() void { unsafe { if test() { ret; } else { ret; } after(); } }";
    let maps = graphs(source);
    let graph = &maps["main"];
    let after = statement_block(graph, source, "after()");
    assert!(!reachable(graph, graph.entry).contains(&after));
    for block in &graph.blocks {
        if let OwnershipFlowTerminator::Return { exited_scopes, .. } = &block.terminator {
            assert_eq!(
                exited_scopes,
                &block.scopes.iter().rev().copied().collect::<Vec<_>>()
            );
            assert_eq!(exited_scopes.len(), 3);
        }
    }
}

#[test]
fn source_control_flow_try_and_deferred_closure_have_separate_returns() {
    let source = "fn main() void { var closure = || nested()?; use(outer()?); }";
    let maps = graphs(source);
    let graph = &maps["main"];
    assert_eq!(graph.deferred.len(), 1);
    let early = graph
        .blocks
        .iter()
        .filter(|block| {
            matches!(
                block.terminator,
                OwnershipFlowTerminator::Return {
                    kind: OwnershipReturnKind::TryFailure,
                    ..
                }
            )
        })
        .count();
    assert_eq!(early, 1);
    let declaration = statement_block(graph, source, "var closure");
    assert!(matches!(
        graph.blocks[declaration].terminator,
        OwnershipFlowTerminator::Opaque {
            early_return: None,
            ..
        }
    ));
    let deferred = &graph.deferred[0].graph;
    assert!(deferred.blocks.iter().any(|block| matches!(
        block.terminator,
        OwnershipFlowTerminator::Return {
            kind: OwnershipReturnKind::TryFailure,
            ..
        }
    )));
    assert!(deferred.blocks.iter().any(|block| matches!(
        block.terminator,
        OwnershipFlowTerminator::Return {
            kind: OwnershipReturnKind::ClosureResult,
            ..
        }
    )));
}

#[test]
fn source_control_flow_invokes_direct_call_arguments_in_written_order() {
    let source = r#"
fn step(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn combine(first: i32, second: i32) i32 { ret first + second; }
fn sequence(value: Option[i32]) Option[i32] {
    const sum = combine(second = later(), first = step(value)?);
    ret Some(sum);
}
fn defer() void {
    const work: fn() i32 = || later();
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = |name| {
        report.ownership_call_graph.iter().find(|callable| callable.id.callable == name)
            .unwrap().control_flow.as_deref().unwrap()
    };
    let invoke = |graph: &OwnershipControlFlow, needle| {
        let start = source.rfind(needle).unwrap();
        graph.blocks.iter().position(|block| block.events.iter().any(
            |event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == start),
        ))
    };

    let sequence = graph("sequence");
    let step = invoke(sequence, "step(value)?").unwrap();
    let combine = invoke(sequence, "combine(second").unwrap();
    let later = sequence.blocks.iter().position(|block| block.events.iter().any(
        |event| matches!(event, OwnershipFlowEvent::Invoke { span }
            if span.start == source.find("later(), first").unwrap()),
    )).unwrap();
    let (success, failure) = sequence.blocks.iter().find_map(|block| match block.terminator {
        OwnershipFlowTerminator::Branch {
            condition: OwnershipBranchCondition::TrySuccess { .. },
            then_target,
            else_target,
        } => Some((then_target, else_target)),
        _ => None,
    }).unwrap();
    // Arguments run in written order (asks.txt В57 -> А, plan C20dz):
    // `later()` runs before `step(value)?` can fail.
    assert!(reachable(sequence, later).contains(&step));
    assert!(reachable(sequence, step).contains(&failure));
    assert!(reachable(sequence, success).contains(&combine));
    assert!(!reachable(sequence, step).contains(&later));
    assert!(!reachable(sequence, failure).contains(&later));
    assert!(!reachable(sequence, failure).contains(&combine));

    let deferred = graph("defer");
    assert!(invoke(deferred, "later();").is_none());
    assert!(invoke(&deferred.deferred[0].graph, "later();").is_some());
}

#[test]
fn source_control_flow_iteration_evaluates_bounds_once_and_protocol_repeats() {
    let source = "fn main() void { for i : lower()..upper() { continue; } after(); }";
    let maps = graphs(source);
    let graph = &maps["main"];
    let input = graph.blocks.iter().position(|block| block.events.iter().any(|event| matches!(event, OwnershipFlowEvent::Evaluate { kind: OwnershipEvaluationKind::IterationInput, spans, .. } if spans.len() == 2))).unwrap();
    let prepare = graph
        .blocks
        .iter()
        .position(|block| {
            block.events.iter().any(|event| {
                matches!(
                    event,
                    OwnershipFlowEvent::IterationProtocol {
                        stage: OwnershipIterationStage::Prepare,
                        ..
                    }
                )
            })
        })
        .unwrap();
    let next = graph
        .blocks
        .iter()
        .position(|block| {
            block.events.iter().any(|event| {
                matches!(
                    event,
                    OwnershipFlowEvent::IterationProtocol {
                        stage: OwnershipIterationStage::Next,
                        ..
                    }
                )
            })
        })
        .unwrap();
    assert!(!reachable(graph, next).contains(&input));
    assert!(!reachable(graph, next).contains(&prepare));
    let continue_block = statement_block(graph, source, "continue;");
    assert!(
        matches!(graph.blocks[continue_block].terminator, OwnershipFlowTerminator::Goto { target, .. } if target == next)
    );
}

#[test]
fn source_control_flow_disabled_cfg_is_absent() {
    let source = "@cfg(target_os = \"impossible\") fn absent() void {} fn main() void { @cfg(target_os = \"impossible\") { hidden(); } visible(); }";
    let maps = graphs(source);
    assert!(!maps.contains_key("absent"));
    let graph = &maps["main"];
    assert!(!graph.blocks.iter().flat_map(|block| &block.events).any(|event| matches!(event, OwnershipFlowEvent::Statement(span) if span.start == source.find("hidden()").unwrap())));
    assert!(reachable(graph, graph.entry).contains(&statement_block(graph, source, "visible()")));
}

#[test]
fn source_control_flow_limits_apply_per_function_and_publish_no_partial_map() {
    // The limits apply to each function's graph (the whole program may use
    // `PROGRAM_FLOW_FACTOR` times as much): one function exceeding them
    // fails the whole map.
    let program = parse("fn first() void { if true { first(); } else { first(); } } fn main() void {}");
    for limits in [
        FlowLimits {
            blocks: 3,
            ..FlowLimits::default()
        },
        FlowLimits {
            edges: 1,
            ..FlowLimits::default()
        },
        FlowLimits {
            nodes: 1,
            ..FlowLimits::default()
        },
        FlowLimits {
            depth: 0,
            ..FlowLimits::default()
        },
    ] {
        let mut analyzer = Analyzer::new();
        let result = analyzer
            .record_ownership_control_flow_with_limits(&program, &mut || Ok(()), limits)
            .unwrap();
        assert!(result.is_empty());
        assert!(analyzer.errors.iter().any(|error| error.code == "S14"));
    }
}

#[test]
fn source_control_flow_cancellation_polls_within_expression_regions() {
    let program = parse("fn main() void { use(1 + 2 + 3 + 4 + 5); }");
    let mut analyzer = Analyzer::new();
    let mut polls = 0;
    let result = analyzer.record_ownership_control_flow(&program, &mut || {
        polls += 1;
        if polls == 12 {
            Err(crate::cancel::Cancelled)
        } else {
            Ok(())
        }
    });
    assert!(matches!(result, Err(crate::cancel::Cancelled)));
    assert_eq!(polls, 12);
}

#[test]
fn source_control_flow_nested_loops_transfer_to_innermost_targets() {
    let source = "fn main() void { for var outer = 0; outer < 3; outer++ { for var inner = 0; inner < 2; inner++ { if test() { continue; } break; } outer_after(); } done(); }";
    let maps = graphs(source);
    let graph = &maps["main"];
    let inner_update = expression_block(graph, source, "inner++");
    let outer_update = expression_block(graph, source, "outer++");
    let continue_block = statement_block(graph, source, "continue;");
    assert!(
        matches!(graph.blocks[continue_block].terminator, OwnershipFlowTerminator::Goto { target, .. } if target == inner_update && target != outer_update)
    );
    let break_block = statement_block(graph, source, "break;");
    let after = statement_block(graph, source, "outer_after()");
    assert!(
        matches!(graph.blocks[break_block].terminator, OwnershipFlowTerminator::Goto { target, .. } if target == after)
    );
    assert!(reachable(graph, after).contains(&outer_update));
}

#[test]
fn source_control_flow_try_failures_in_loop_regions_exit_entire_callable() {
    let source = "fn main() void { for var i = init()?; condition()?; update()? { body(); } for j : low()?..high()? { body_two(); } }";
    let maps = graphs(source);
    let graph = &maps["main"];
    let mut regions = BTreeSet::new();
    for block in &graph.blocks {
        let failure = match block.terminator {
            OwnershipFlowTerminator::Opaque {
                early_return: Some(failure),
                ..
            } => failure,
            OwnershipFlowTerminator::Opaque {
                normal,
                early_return: None,
            } => match graph.blocks[normal].terminator {
                OwnershipFlowTerminator::Branch {
                    condition: OwnershipBranchCondition::TrySuccess { .. },
                    else_target,
                    ..
                } => else_target,
                _ => continue,
            },
            _ => continue,
        };
        let OwnershipFlowTerminator::Return {
            kind: OwnershipReturnKind::TryFailure,
            exited_scopes,
            ..
        } = &graph.blocks[failure].terminator
        else {
            panic!("try failure is a return");
        };
        assert!(graph.blocks[failure].terminator.successors().is_empty());
        assert_eq!(
            exited_scopes,
            &block.scopes.iter().rev().copied().collect::<Vec<_>>()
        );
        assert!(
            exited_scopes
                .iter()
                .any(|scope| graph.scopes[*scope].kind == OwnershipFlowScopeKind::Loop)
        );
        for event in &block.events {
            if let OwnershipFlowEvent::Evaluate { kind, .. } = event {
                regions.insert(format!("{kind:?}"));
            }
        }
    }
    for expected in ["Statement", "Condition", "LoopUpdate", "IterationInput"] {
        assert!(regions.contains(expected));
    }
}

#[test]
fn source_control_flow_validator_rejects_broken_targets_scopes_and_transfers() {
    let maps = graphs("fn main() void { unsafe { consume(); } }");
    let graph = maps["main"].as_ref();
    graph.validate().unwrap();
    let mut invalid = graph.clone();
    invalid.entry = invalid.blocks.len();
    assert!(invalid.validate().unwrap_err().contains("entry"));
    let mut invalid = graph.clone();
    invalid.entry = 1;
    assert!(invalid.validate().unwrap_err().contains("entry"));
    let mut invalid = graph.clone();
    invalid.blocks[invalid.entry].scopes.push(usize::MAX);
    assert!(invalid.validate().is_err());
    let mut invalid = graph.clone();
    invalid.scopes[1].parent = Some(1);
    assert!(invalid.validate().unwrap_err().contains("parent"));
    let mut invalid = graph.clone();
    invalid.blocks[invalid.entry].terminator = OwnershipFlowTerminator::Goto {
        target: usize::MAX,
        exited_scopes: Vec::new(),
    };
    assert!(invalid.validate().unwrap_err().contains("target"));
    let mut invalid = graph.clone();
    let exit = invalid.blocks.iter_mut().find(|block| matches!(&block.terminator, OwnershipFlowTerminator::Goto { exited_scopes, .. } if !exited_scopes.is_empty())).unwrap();
    let OwnershipFlowTerminator::Goto { exited_scopes, .. } = &mut exit.terminator else {
        unreachable!()
    };
    exited_scopes.clear();
    assert!(invalid.validate().unwrap_err().contains("exited scopes"));
    let mut invalid = graph.clone();
    invalid.blocks[invalid.entry].terminator = OwnershipFlowTerminator::Stop {
        exited_scopes: Vec::new(),
    };
    assert!(
        invalid
            .validate()
            .unwrap_err()
            .contains("exit every active scope")
    );
}

#[test]
fn source_control_flow_expression_fanout_and_deferred_work_are_bounded() {
    let source = format!(
        "fn main() void {{ use({}); }}",
        std::iter::repeat_n("1", 100).collect::<Vec<_>>().join(",")
    );
    let program = parse(&source);
    let mut analyzer = Analyzer::new();
    let result = analyzer
        .record_ownership_control_flow_with_limits(
            &program,
            &mut || Ok(()),
            FlowLimits {
                nodes: 40,
                ..FlowLimits::default()
            },
        )
        .unwrap();
    assert!(result.is_empty());
    assert!(analyzer.errors.iter().any(|error| error.code == "S14"));
    let program = parse("fn main() void { var closure = || || || || value; }");
    let mut analyzer = Analyzer::new();
    let result = analyzer
        .record_ownership_control_flow_with_limits(
            &program,
            &mut || Ok(()),
            FlowLimits {
                depth: 2,
                ..FlowLimits::default()
            },
        )
        .unwrap();
    assert!(result.is_empty());
    assert!(analyzer.errors.iter().any(|error| error.code == "S14"));
}

#[test]
fn source_control_flow_opaque_scan_accepts_deep_binary_expression() {
    let source = format!(
        "fn main() void {{ use({}); }}",
        std::iter::repeat_n("1", 200).collect::<Vec<_>>().join("+")
    );
    let maps = graphs(&source);
    maps["main"].validate().unwrap();
    assert!(
        maps["main"]
            .blocks
            .iter()
            .any(|block| block.events.iter().any(|event| matches!(
                event,
                OwnershipFlowEvent::Evaluate {
                    kind: OwnershipEvaluationKind::Statement,
                    ..
                }
            )))
    );
}

fn evaluation_block(graph: &OwnershipControlFlow, source: &str, text: &str) -> usize {
    let start = source.find(text).unwrap();
    graph
        .blocks
        .iter()
        .position(|block| {
            block.events.iter().any(|event| {
                matches!(event, OwnershipFlowEvent::Evaluate { spans, .. }
                    if spans.iter().any(|span| span.start == start))
            })
        })
        .unwrap_or_else(|| panic!("missing evaluation {text}"))
}

#[test]
fn source_control_flow_logical_skip_excludes_rhs_and_its_try_exit() {
    for (operator, right_on) in [("&&", true), ("||", false)] {
        let source =
            format!("fn main() void {{ var value = left() {operator} right()?; done(); }}");
        let maps = graphs(&source);
        let graph = &maps["main"];
        graph.validate().unwrap();
        let left = source.find("left()").unwrap();
        let (then_target, else_target) = graph
            .blocks
            .iter()
            .find_map(|block| match block.terminator {
                OwnershipFlowTerminator::Branch {
                    condition: OwnershipBranchCondition::Expression(span),
                    then_target,
                    else_target,
                } if span.start == left => Some((then_target, else_target)),
                _ => None,
            })
            .unwrap();
        let (rhs, skip) = if right_on {
            (then_target, else_target)
        } else {
            (else_target, then_target)
        };
        let skip_path = reachable(graph, skip);
        let rhs_path = reachable(graph, rhs);
        let rhs_evaluation = evaluation_block(graph, &source, "right()");
        assert!(!skip_path.contains(&rhs_evaluation));
        assert!(rhs_path.contains(&rhs_evaluation));
        let failures = graph
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(id, block)| {
                matches!(
                    block.terminator,
                    OwnershipFlowTerminator::Return {
                        kind: OwnershipReturnKind::TryFailure,
                        ..
                    }
                )
                .then_some(id)
            })
            .collect::<Vec<_>>();
        assert_eq!(failures.len(), 1);
        assert!(!skip_path.contains(&failures[0]));
        assert!(rhs_path.contains(&failures[0]));
        assert!(skip_path.iter().any(|id| graph.blocks[*id].events.iter().any(|event| {
            matches!(event, OwnershipFlowEvent::ExpressionResult { span, value: OwnershipExpressionResult::Boolean(value) }
                if span.start == left && *value == !right_on)
        })));
        assert!(rhs_path.iter().any(|id| graph.blocks[*id].events.iter().any(|event| {
            matches!(event, OwnershipFlowEvent::ExpressionResult { span, value: OwnershipExpressionResult::Truth(_) } if span.start == left)
        })));
    }
}

#[test]
fn source_control_flow_eager_failure_skips_later_operand_and_preserves_unary_result() {
    let source = "fn main() void { var value = -(first()? + later()); done(); }";
    let maps = graphs(source);
    let graph = &maps["main"];
    let (success, failure) = graph
        .blocks
        .iter()
        .find_map(|block| match block.terminator {
            OwnershipFlowTerminator::Branch {
                condition: OwnershipBranchCondition::TrySuccess { operand, .. },
                then_target,
                else_target,
            } if operand.start == source.find("first()").unwrap() => {
                Some((then_target, else_target))
            }
            _ => None,
        })
        .unwrap();
    let later = evaluation_block(graph, source, "later()");
    let done = statement_block(graph, source, "done()");
    assert!(reachable(graph, success).contains(&later));
    assert!(reachable(graph, success).contains(&done));
    assert!(!reachable(graph, failure).contains(&later));
    assert!(!reachable(graph, failure).contains(&done));
    assert!(
        graph
            .blocks
            .iter()
            .flat_map(|block| &block.events)
            .any(|event| matches!(
                event,
                OwnershipFlowEvent::ExpressionResult {
                    value: OwnershipExpressionResult::Unary {
                        op: UnaryOpKind::Neg,
                        ..
                    },
                    ..
                }
            ))
    );
    assert!(
        graph
            .blocks
            .iter()
            .flat_map(|block| &block.events)
            .any(|event| matches!(
                event,
                OwnershipFlowEvent::ExpressionResult {
                    value: OwnershipExpressionResult::Binary {
                        op: BinOpKind::Add,
                        ..
                    },
                    ..
                }
            ))
    );
    assert!(!graph.blocks.iter().any(|block| matches!(
        block.terminator,
        OwnershipFlowTerminator::Opaque {
            early_return: Some(_),
            ..
        }
    )));
}

#[test]
fn source_control_flow_wrappers_keep_distinct_result_identities() {
    let source =
        "fn main() void { if !(left() && right()?) { body(); } var value = (first()? as i32); }";
    let maps = graphs(source);
    let graph = &maps["main"];
    let not_start = source.find('!').unwrap();
    assert!(graph.blocks.iter().any(|block| matches!(block.terminator,
        OwnershipFlowTerminator::Branch { condition: OwnershipBranchCondition::Expression(span), .. } if span.start == not_start)));
    assert!(graph.blocks.iter().flat_map(|block| &block.events).any(|event| matches!(event,
        OwnershipFlowEvent::ExpressionResult { span, value: OwnershipExpressionResult::Unary { op: UnaryOpKind::Not, .. } } if span.start == not_start)));
    assert!(
        graph
            .blocks
            .iter()
            .flat_map(|block| &block.events)
            .any(|event| matches!(
                event,
                OwnershipFlowEvent::ExpressionResult {
                    value: OwnershipExpressionResult::Cast(_),
                    ..
                }
            ))
    );
    assert_eq!(
        graph
            .blocks
            .iter()
            .filter(|block| matches!(
                block.terminator,
                OwnershipFlowTerminator::Return {
                    kind: OwnershipReturnKind::TryFailure,
                    ..
                }
            ))
            .count(),
        2
    );
}

#[test]
fn source_control_flow_opaque_context_and_deferred_controls_stay_separate() {
    let source =
        "fn main() void { consume(left() && right()?); var closure = || left() || right()?; }";
    let maps = graphs(source);
    let graph = &maps["main"];
    assert_eq!(graph.deferred.len(), 1);
    assert!(
        !graph
            .blocks
            .iter()
            .any(|block| matches!(block.terminator, OwnershipFlowTerminator::Branch { .. }))
    );
    assert_eq!(
        graph
            .blocks
            .iter()
            .filter(|block| matches!(
                block.terminator,
                OwnershipFlowTerminator::Return {
                    kind: OwnershipReturnKind::TryFailure,
                    ..
                }
            ))
            .count(),
        1
    );
    let deferred = &graph.deferred[0].graph;
    assert!(deferred.blocks.iter().any(|block| matches!(
        block.terminator,
        OwnershipFlowTerminator::Branch {
            condition: OwnershipBranchCondition::TrySuccess { .. },
            ..
        }
    )));
    assert_eq!(
        deferred
            .blocks
            .iter()
            .filter(|block| matches!(
                block.terminator,
                OwnershipFlowTerminator::Return {
                    kind: OwnershipReturnKind::TryFailure,
                    ..
                }
            ))
            .count(),
        1
    );
}

#[test]
fn source_control_flow_refinement_is_iterative_bounded_and_cancellable() {
    let source = format!(
        "fn main() void {{ var value = {}; }}",
        std::iter::repeat_n("1", 200).collect::<Vec<_>>().join("+")
    );
    let maps = graphs(&source);
    let graph = &maps["main"];
    assert_eq!(
        graph
            .blocks
            .iter()
            .flat_map(|block| &block.events)
            .filter(|event| matches!(
                event,
                OwnershipFlowEvent::ExpressionResult {
                    value: OwnershipExpressionResult::Binary { .. },
                    ..
                }
            ))
            .count(),
        199
    );
    let program = parse(&source);
    let mut analyzer = Analyzer::new();
    let limited = analyzer
        .record_ownership_control_flow_with_limits(
            &program,
            &mut || Ok(()),
            FlowLimits {
                blocks: 10,
                ..FlowLimits::default()
            },
        )
        .unwrap();
    assert!(limited.is_empty());
    assert!(analyzer.errors.iter().any(|error| error.code == "S14"));
    let mut polls = 0;
    let cancelled = analyzer.record_ownership_control_flow(&program, &mut || {
        polls += 1;
        if polls == 100 {
            Err(crate::cancel::Cancelled)
        } else {
            Ok(())
        }
    });
    assert!(matches!(cancelled, Err(crate::cancel::Cancelled)));
    assert_eq!(polls, 100);
}

#[test]
fn source_control_flow_named_assignment_completes_its_value_first() {
    let source = r#"
struct Pair { left: i32, right: i32 }
fn produce(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn assign(value: Option[i32]) Option[i32] {
    var total = 0;
    (total) = produce(value)? + later();
    var pair = Pair { left: 0, right: 0 };
    pair.left = later();
    ret Some(total + pair.left);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "assign")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
    };
    // Parentheses around an assigned place are dropped.
    let target = source.find("total) =").unwrap();
    let store = block_with(&|event| {
        matches!(event, OwnershipFlowEvent::ExpressionResult {
            value: OwnershipExpressionResult::NamedAssignment { target: span, .. }, ..
        } if span.start == target)
    })
    .expect("named assignment result");
    let later = source.find("later();").unwrap();
    let invoke_later = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == later),
    )
    .expect("the assigned value's calls are scheduled");
    let failure = graph
        .blocks
        .iter()
        .find_map(|block| match block.terminator {
            OwnershipFlowTerminator::Branch {
                condition: OwnershipBranchCondition::TrySuccess { .. },
                else_target,
                ..
            } => Some(else_target),
            _ => None,
        })
        .unwrap();
    assert!(reachable(graph, invoke_later).contains(&store));
    assert!(!reachable(graph, failure).contains(&store));
    assert!(!reachable(graph, store).contains(&invoke_later));

    // A field target is a place update: its value is scheduled too.
    let field_value = source.rfind("later();").unwrap();
    assert!(
        block_with(&|event| {
            matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == field_value)
        })
        .is_some()
    );
}

#[test]
fn source_control_flow_named_compound_assignment_reads_target_before_value() {
    let source = r#"
fn produce(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn accumulate(value: Option[i32]) Option[i32] {
    var total = 1;
    total += produce(value)? * later();
    ret Some(total);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "accumulate")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let read = block_with(&|event| {
        matches!(
            event,
            OwnershipFlowEvent::ExpressionResult {
                value: OwnershipExpressionResult::NamedTargetRead(_),
                ..
            }
        )
    });
    let store = block_with(&|event| {
        matches!(
            event,
            OwnershipFlowEvent::ExpressionResult {
                value: OwnershipExpressionResult::NamedCompoundAssignment {
                    op: CompoundAssignOp::Add,
                    ..
                },
                ..
            }
        )
    });
    let produce = source.find("produce(value)?").unwrap();
    let invoke_produce = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == produce),
    );
    let failure = graph
        .blocks
        .iter()
        .find_map(|block| match block.terminator {
            OwnershipFlowTerminator::Branch {
                condition: OwnershipBranchCondition::TrySuccess { .. },
                else_target,
                ..
            } => Some(else_target),
            _ => None,
        })
        .unwrap();
    assert!(reachable(graph, read).contains(&invoke_produce));
    assert!(reachable(graph, invoke_produce).contains(&store));
    assert!(!reachable(graph, invoke_produce).contains(&read));
    assert!(!reachable(graph, failure).contains(&store));
}

#[test]
fn source_control_flow_named_increments_have_result_identities() {
    let source = "fn main() void { var count = 0; count++; --count; for var i = 0; i < 3; i++ { after(); } }";
    let maps = graphs(source);
    let graph = maps.get("main").unwrap();
    let increments: Vec<(usize, bool)> = graph
        .blocks
        .iter()
        .flat_map(|block| block.events.iter())
        .filter_map(|event| match event {
            OwnershipFlowEvent::ExpressionResult {
                value: OwnershipExpressionResult::NamedIncDec { target, prefix, .. },
                ..
            } => Some((target.start, *prefix)),
            _ => None,
        })
        .collect();
    for (needle, prefix) in [("count++", false), ("count;", true), ("i++", false)] {
        let start = source.find(needle).unwrap();
        assert!(
            increments.contains(&(start, prefix)),
            "{needle}: {increments:?}"
        );
    }
    graph.validate().unwrap();
}

#[test]
fn source_control_flow_invokes_resolved_methods_after_receiver_and_written_arguments() {
    let source = r#"
struct Counter { value: i32 }
impl Counter {
    fn add(self: &Counter, first: i32, second: i32) i32 { ret self.value + first + second; }
}
fn make() Counter { ret Counter { value: 1 }; }
fn step(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn sum(value: Option[i32]) Option[i32] {
    const counter = make();
    const total = counter.add(second = later(), first = step(value)?);
    ret Some(total);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "sum")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let invoke = |needle: &str| {
        let start = source.find(needle).unwrap();
        graph
            .blocks
            .iter()
            .position(|block| {
                block.events.iter().any(|event| {
                    matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == start)
                })
            })
            .unwrap_or_else(|| panic!("missing invoke {needle}"))
    };
    let add = invoke("counter.add(");
    let step = invoke("step(value)?");
    let later = invoke("later(), first");
    let failure = graph
        .blocks
        .iter()
        .find_map(|block| match block.terminator {
            OwnershipFlowTerminator::Branch {
                condition: OwnershipBranchCondition::TrySuccess { .. },
                else_target,
                ..
            } => Some(else_target),
            _ => None,
        })
        .unwrap();
    // The actuals run in written order (plan C20dz): `second` first.
    assert!(reachable(graph, later).contains(&step));
    assert!(!reachable(graph, step).contains(&later));
    assert!(reachable(graph, step).contains(&add));
    assert!(!reachable(graph, failure).contains(&add));
}

#[test]
fn source_control_flow_invokes_associated_functions_without_a_namespace_operand() {
    let source = r#"
struct Counter { value: i32 }
impl Counter {
    fn create(first: i32, second: i32) Counter { ret Counter { value: first + second }; }
    fn get(self: &Counter) i32 { ret self.value; }
}
fn step(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn build(value: Option[i32]) Option[i32] {
    const counter = Counter.create(second = later(), first = step(value)?);
    ret Some(Counter.get(&counter));
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "build")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let invoke = |needle: &str| {
        let start = source.find(needle).unwrap();
        graph.blocks.iter().position(|block| {
            block.events.iter().any(
                |event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == start),
            )
        })
    };
    let create = invoke("Counter.create(").expect("associated call is scheduled");
    let step = invoke("step(value)?").unwrap();
    let later = invoke("later(), first").unwrap();
    // Written order (plan C20dz): `second = later()` runs first.
    assert!(reachable(graph, later).contains(&step));
    assert!(reachable(graph, step).contains(&create));
    assert!(!reachable(graph, step).contains(&later));
    // A receiver passed explicitly through the type name is scheduled as an
    // ordinary positional argument.
    assert!(invoke("Counter.get(").is_some());
}

#[test]
fn source_control_flow_place_updates_evaluate_address_operands_before_value() {
    let source = r#"
struct Pair { left: i32, right: i32 }
fn slot(value: Option[usize]) Option[usize] { ret value; }
fn later() i32 { ret 2; }
fn store(value: Option[usize]) Option[usize] {
    var values: [i32; 3] = [0, 0, 0];
    values[slot(value)?] = later();
    var pair = Pair { left: 0, right: 0 };
    pair.left += later();
    pair.right++;
    ret Some(0);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "store")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
    };
    let invoke = |needle: &str| {
        let start = source.find(needle).unwrap();
        block_with(
            &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == start),
        )
        .unwrap_or_else(|| panic!("missing invoke {needle}"))
    };
    let update = |needle: &str| {
        let start = source.find(needle).unwrap();
        block_with(&|event| {
            matches!(event, OwnershipFlowEvent::ExpressionResult {
                value: OwnershipExpressionResult::PlaceUpdate { target, .. }, ..
            } if target.start == start)
        })
        .unwrap_or_else(|| panic!("missing place update {needle}"))
    };
    let index = invoke("slot(value)?");
    let value = invoke("later();\n    var pair");
    let indexed = update("values[slot");
    let failure = graph
        .blocks
        .iter()
        .find_map(|block| match block.terminator {
            OwnershipFlowTerminator::Branch {
                condition: OwnershipBranchCondition::TrySuccess { .. },
                else_target,
                ..
            } => Some(else_target),
            _ => None,
        })
        .unwrap();
    assert!(reachable(graph, index).contains(&value));
    assert!(!reachable(graph, value).contains(&index));
    assert!(reachable(graph, value).contains(&indexed));
    assert!(!reachable(graph, failure).contains(&value));

    let compound_value = invoke("later();\n    pair.right");
    let compound = update("pair.left");
    assert!(reachable(graph, compound_value).contains(&compound));
    // A compound update reads its place before evaluating the value.
    let left = source.find("pair.left").unwrap();
    let read = block_with(&|event| {
        matches!(event, OwnershipFlowEvent::ExpressionResult {
            value: OwnershipExpressionResult::PlaceTargetRead(span), ..
        } if span.start == left)
    })
    .expect("compound place read");
    assert!(reachable(graph, read).contains(&compound_value));
    assert!(!reachable(graph, compound_value).contains(&read));
    assert!(reachable(graph, compound).contains(&update("pair.right")));
}

#[test]
fn source_control_flow_index_reads_evaluate_object_then_index() {
    let source = r#"
fn values() [i32; 3] { ret [1, 2, 3]; }
fn position(value: Option[usize]) Option[usize] { ret value; }
fn read(value: Option[usize]) Option[i32] {
    const item = values()[position(value)?];
    ret Some(item);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "read")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let at = |needle: &str| source.find(needle).unwrap();
    let object = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("values()[")),
    );
    let index = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("position(value)?")),
    );
    let read = block_with(&|event| {
        matches!(
            event,
            OwnershipFlowEvent::ExpressionResult {
                value: OwnershipExpressionResult::Index { .. },
                ..
            }
        )
    });
    assert!(reachable(graph, object).contains(&index));
    assert!(!reachable(graph, index).contains(&object));
    assert!(reachable(graph, index).contains(&read));
}

#[test]
fn source_control_flow_field_reads_evaluate_expression_objects() {
    let source = r#"
struct Pair { left: i32, right: i32 }
fn make(value: Option[i32]) Option[Pair] {
    ret Some(Pair { left: value?, right: 0 });
}
fn sum(value: Option[i32]) Option[i32] {
    const pair = Pair { left: 1, right: 2 };
    const total = make(value)?.left + pair.right;
    ret Some(total);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "sum")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let fields: Vec<&str> = graph
        .blocks
        .iter()
        .flat_map(|block| block.events.iter())
        .filter_map(|event| match event {
            OwnershipFlowEvent::ExpressionResult {
                value: OwnershipExpressionResult::Field { field, .. },
                ..
            } => Some(field.as_str()),
            _ => None,
        })
        .collect();
    // `make(value)?.left` evaluates its object; `pair.right` is a name chain.
    assert_eq!(fields, ["left"]);
    let make = source.find("make(value)?").unwrap();
    assert!(graph.blocks.iter().any(|block| {
        block
            .events
            .iter()
            .any(|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == make))
    }));
    graph.validate().unwrap();
}

#[test]
fn source_control_flow_variant_constructors_schedule_payloads() {
    let source = r#"
fn produce(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn wrap(value: Option[i32]) Option[i32] {
    const choice: Result[i32, i32] = Ok(later());
    ret Some(produce(value)? + later());
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "wrap")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let constructors: Vec<(usize, &str)> = graph
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(id, block)| block.events.iter().map(move |event| (id, event)))
        .filter_map(|(id, event)| match event {
            OwnershipFlowEvent::ExpressionResult {
                value: OwnershipExpressionResult::VariantConstructor { variant },
                ..
            } => Some((id, variant.as_str())),
            _ => None,
        })
        .collect();
    let names: BTreeSet<&str> = constructors.iter().map(|(_, name)| *name).collect();
    assert_eq!(names, BTreeSet::from(["Ok", "Some"]));
    let some = constructors
        .iter()
        .find(|(_, name)| *name == "Some")
        .unwrap()
        .0;
    let produce = source.find("produce(value)?").unwrap();
    let invoke = graph
        .blocks
        .iter()
        .position(|block| {
            block
                .events
                .iter()
                .any(|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == produce))
        })
        .unwrap();
    assert!(reachable(graph, invoke).contains(&some));
}

#[test]
fn source_control_flow_struct_initializers_follow_written_order() {
    let source = r#"
struct Pair { left: i32, right: i32 }
fn produce(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn build(value: Option[i32]) Option[i32] {
    const pair = Pair { right: later(), left: produce(value)? };
    ret Some(pair.left);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "build")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let invoke = |needle: &str| {
        let start = source.find(needle).unwrap();
        graph
            .blocks
            .iter()
            .position(|block| {
                block.events.iter().any(
                    |event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == start),
                )
            })
            .unwrap()
    };
    let built = graph
        .blocks
        .iter()
        .position(|block| {
            block.events.iter().any(|event| {
                matches!(
                    event,
                    OwnershipFlowEvent::ExpressionResult {
                        value: OwnershipExpressionResult::StructInit { .. },
                        ..
                    }
                )
            })
        })
        .unwrap();
    // `right` is written first, so its value runs before `left`'s (D-049).
    let left = invoke("produce(value)?");
    let right = invoke("later(), left");
    assert!(reachable(graph, right).contains(&left));
    assert!(!reachable(graph, left).contains(&right));
    assert!(reachable(graph, left).contains(&built));
}

#[test]
fn source_control_flow_array_literals_evaluate_elements_in_order() {
    let source = r#"
fn produce(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn gather(value: Option[i32]) Option[i32] {
    const values: [i32; 2] = [produce(value)?, later()];
    ret Some(values[0]);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "gather")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let position = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let at = |needle: &str| source.find(needle).unwrap();
    let first = position(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("produce(value)?")),
    );
    let second = position(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("later()]")),
    );
    let array = position(&|event| {
        matches!(
            event,
            OwnershipFlowEvent::ExpressionResult {
                value: OwnershipExpressionResult::ArrayLiteral { len: 2 },
                ..
            }
        )
    });
    assert!(reachable(graph, first).contains(&second));
    assert!(!reachable(graph, second).contains(&first));
    assert!(reachable(graph, second).contains(&array));
}

#[test]
fn source_control_flow_match_expressions_branch_per_arm_and_guard() {
    let source = r#"
fn check(value: i32) bool { ret value > 1; }
fn produce(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn choose(value: Option[i32]) Option[i32] {
    const picked = match value {
        Some(inner) if check(inner): produce(Some(inner))?,
        Some(inner): later(),
        None: 0,
    };
    ret Some(picked);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "choose")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let invoke = |needle: &str| {
        let start = source.find(needle).unwrap();
        graph
            .blocks
            .iter()
            .position(|block| {
                block.events.iter().any(
                    |event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == start),
                )
            })
            .unwrap_or_else(|| panic!("missing invoke {needle}"))
    };
    let arm_tests: Vec<usize> = graph
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| {
            matches!(
                block.terminator,
                OwnershipFlowTerminator::Branch {
                    condition: OwnershipBranchCondition::MatchArm { .. },
                    ..
                }
            )
        })
        .map(|(id, _)| id)
        .collect();
    assert_eq!(arm_tests.len(), 3);
    let guard = invoke("check(inner)");
    let guarded_body = invoke("produce(Some(inner))?");
    let fallback_body = invoke("later(),");
    let matched = graph
        .blocks
        .iter()
        .position(|block| {
            block.events.iter().any(|event| {
                matches!(
                    event,
                    OwnershipFlowEvent::ExpressionResult {
                        value: OwnershipExpressionResult::Match { arms: 3 },
                        ..
                    }
                )
            })
        })
        .unwrap();
    // A failed guard tries the next arm; arm bodies are alternatives.
    assert!(reachable(graph, guard).contains(&guarded_body));
    assert!(reachable(graph, guard).contains(&fallback_body));
    assert!(!reachable(graph, guarded_body).contains(&fallback_body));
    assert!(reachable(graph, fallback_body).contains(&matched));
    // A value-producing match with no matching arm stops (lowering traps).
    assert!(graph.blocks.iter().any(|block| matches!(
        block.terminator,
        OwnershipFlowTerminator::Stop { .. }
    ) && block.events.is_empty()));
    graph.validate().unwrap();
}

#[test]
fn source_control_flow_invokes_generic_call_arguments_in_written_order() {
    let source = r#"
fn pick[T](first: T, second: T) T { ret first; }
fn step(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn choose(value: Option[i32]) Option[i32] {
    const chosen = pick(second = later(), first = step(value)?);
    ret Some(chosen);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "choose")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let invoke = |needle: &str| {
        let start = source.find(needle).unwrap();
        graph
            .blocks
            .iter()
            .position(|block| {
                block.events.iter().any(
                    |event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == start),
                )
            })
            .unwrap_or_else(|| panic!("missing invoke {needle}"))
    };
    let pick = invoke("pick(second");
    let first = invoke("step(value)?");
    let second = invoke("later(), first");
    // Written order (plan C20dz): `second` runs before `first`.
    assert!(reachable(graph, second).contains(&first));
    assert!(!reachable(graph, first).contains(&second));
    assert!(reachable(graph, first).contains(&pick));
}

#[test]
fn source_control_flow_diverging_and_unsafe_calls_are_scheduled() {
    let source = r#"
fn fail(code: i32) ! { fail(code) }
unsafe fn raw(value: i32) i32 { ret value; }
fn later() i32 { ret 2; }
fn after(value: i32) void {}
fn check(flag: bool) i32 {
    var value: i32 = 0;
    unsafe { value = raw(later()); }
    if flag { fail(later()); }
    after(value);
    ret value;
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "check")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let invoke = |needle: &str| {
        let start = source.find(needle).unwrap();
        graph
            .blocks
            .iter()
            .position(|block| {
                block.events.iter().any(
                    |event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == start),
                )
            })
            .unwrap_or_else(|| panic!("missing invoke {needle}"))
    };
    invoke("raw(later())");
    let fail = invoke("fail(later())");
    // A `!` callee ends its path: nothing after the call is reachable from it.
    assert!(matches!(
        graph.blocks[fail].terminator,
        OwnershipFlowTerminator::Stop { .. }
    ));
    let after = statement_block(graph, source, "after(value)");
    assert!(!reachable(graph, fail).contains(&after));
    graph.validate().unwrap();
}

#[test]
fn source_control_flow_local_function_values_invoke_after_arguments() {
    let source = r#"
fn step(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn apply(value: Option[i32], callback: fn(i32, i32) i32) Option[i32] {
    const total = callback(step(value)?, later());
    ret Some(total);
}
// A library (no `main`) is open: calls through fn values stay indirect.
fn keep() void { const keep: fn(i32, i32) i32 = |a, b| a + b; }
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "apply")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let at = |needle: &str| source.find(needle).unwrap();
    let first = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("step(value)?")),
    );
    let second = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("later())")),
    );
    let indirect = block_with(
        &|event| matches!(event, OwnershipFlowEvent::IndirectInvoke { span } if span.start == at("callback(step")),
    );
    let failure = graph
        .blocks
        .iter()
        .find_map(|block| match block.terminator {
            OwnershipFlowTerminator::Branch {
                condition: OwnershipBranchCondition::TrySuccess { .. },
                else_target,
                ..
            } => Some(else_target),
            _ => None,
        })
        .unwrap();
    assert!(reachable(graph, first).contains(&second));
    assert!(reachable(graph, second).contains(&indirect));
    assert!(!reachable(graph, failure).contains(&indirect));
}

#[test]
fn source_control_flow_dynamic_methods_invoke_after_receiver_and_arguments() {
    let source = r#"
trait Scaled { fn scale(self: &Self, factor: i32, offset: i32) i32; }
struct Counter { value: i32 }
impl Scaled for Counter {
    fn scale(self: &Counter, factor: i32, offset: i32) i32 { ret self.value * factor + offset; }
}
fn step(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn measure(value: Option[i32]) Option[i32] {
    var shape: dyn Scaled = Counter { value: 3 };
    const total = shape.scale(step(value)?, later());
    ret Some(total);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "measure")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let at = |needle: &str| source.find(needle).unwrap();
    let first = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("step(value)?")),
    );
    let second = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("later())")),
    );
    let dynamic = block_with(
        // The program is closed (one non-generic implementation), so the
        // call is a modeled `DynamicInvoke`.
        &|event| matches!(event, OwnershipFlowEvent::DynamicInvoke { span } if span.start == at("shape.scale")),
    );
    assert!(reachable(graph, first).contains(&second));
    assert!(reachable(graph, second).contains(&dynamic));
    assert!(!reachable(graph, dynamic).contains(&first));
}

#[test]
fn source_control_flow_format_calls_schedule_expanded_arguments() {
    let source = r#"
fn show(template: str, ...args: Display) void {}
fn step(value: Option[i32]) Option[i32] { ret value; }
fn later() i32 { ret 2; }
fn report(value: Option[i32]) Option[i32] {
    show("first {} then {later()}", step(value)?);
    ret Some(1);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "report")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let at = |needle: &str| source.find(needle).unwrap();
    let explicit = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("step(value)?")),
    );
    // Placeholder expressions are evaluated as regions of their own.
    let placeholder = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Evaluate { spans, .. } if spans[0].start == at("later()}")),
    );
    let shown = block_with(
        &|event| matches!(event, OwnershipFlowEvent::FormatInvoke { span } if span.start == at("show(\"first")),
    );
    let failure = graph
        .blocks
        .iter()
        .find_map(|block| match block.terminator {
            OwnershipFlowTerminator::Branch {
                condition: OwnershipBranchCondition::TrySuccess { .. },
                else_target,
                ..
            } => Some(else_target),
            _ => None,
        })
        .unwrap();
    // Written order (plan C20ec): the template's `{later()}` placeholder,
    // then the explicit `{}` argument.
    assert!(reachable(graph, placeholder).contains(&explicit));
    assert!(!reachable(graph, explicit).contains(&placeholder));
    assert!(reachable(graph, explicit).contains(&shown));
    assert!(!reachable(graph, failure).contains(&shown));
    graph.validate().unwrap();
}

#[test]
fn source_control_flow_nested_format_calls_expand_in_later_rounds() {
    let source = r#"
fn show(template: str, ...args: Display) void {}
fn count(template: str, ...args: Display) i32 { ret 1; }
fn later() i32 { ret 2; }
fn report() void {
    show("outer {}", count("inner {}", later()));
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "report")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let at = |needle: &str| source.find(needle).unwrap();
    let value = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("later()))")),
    );
    let inner = block_with(
        &|event| matches!(event, OwnershipFlowEvent::FormatInvoke { span } if span.start == at("count(\"inner")),
    );
    let outer = block_with(
        &|event| matches!(event, OwnershipFlowEvent::FormatInvoke { span } if span.start == at("show(\"outer")),
    );
    assert!(reachable(graph, value).contains(&inner));
    assert!(reachable(graph, inner).contains(&outer));
    assert!(!reachable(graph, inner).contains(&value));
}

#[test]
fn format_placeholder_calls_are_recorded_in_the_ownership_call_graph() {
    let source = r#"
fn show(template: str, ...args: Display) void {}
fn later() i32 { ret 2; }
fn report() void { show("value {later()}"); }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let caller = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "report")
        .unwrap();
    let start = source.find("later()}").unwrap();
    assert!(
        caller.calls.iter().any(|call| call.span.start == start),
        "{:?}",
        caller.calls.iter().map(|call| (call.span, &call.target)).collect::<Vec<_>>()
    );
}

#[test]
fn source_control_flow_foreign_calls_invoke_after_arguments() {
    let source = r#"
@api("labs") unsafe fn labs(value: i64) i64;
@syscall(60) fn leave(code: i32) isize { }
fn step(value: Option[i64]) Option[i64] { ret value; }
fn measure(value: Option[i64]) Option[i64] {
    var result: i64 = 0;
    unsafe { result = labs(step(value)?); }
    ret Some(result);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "measure")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let at = |needle: &str| source.find(needle).unwrap();
    let argument = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("step(value)?")),
    );
    let foreign = block_with(
        &|event| matches!(event, OwnershipFlowEvent::ForeignInvoke { span } if span.start == at("labs(step")),
    );
    assert!(reachable(graph, argument).contains(&foreign));
    assert!(!reachable(graph, foreign).contains(&argument));
}

#[test]
fn source_control_flow_runtime_panic_stops_after_its_arguments() {
    let body = r#"
fn later() str { ret "x"; }
fn after() void {}
fn check(flag: bool) void {
    if flag { halt("failed", later()); }
    after();
}
fn main() void {}
"#;
    let report = super::analyze_with_runtime_panic(body);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let source = format!("{}\n{body}", super::TEST_RUNTIME_PANIC);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "check")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let at = |needle: &str| source.find(needle).unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let argument = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == at("later());")),
    );
    let panic = block_with(
        &|event| matches!(event, OwnershipFlowEvent::PanicInvoke { span } if span.start == at("halt(\"failed")),
    );
    assert!(reachable(graph, argument).contains(&panic));
    assert!(matches!(
        graph.blocks[panic].terminator,
        OwnershipFlowTerminator::Stop { .. }
    ));
    let after = statement_block(graph, &source, "after();");
    assert!(!reachable(graph, panic).contains(&after));
    graph.validate().unwrap();
}

#[test]
fn source_control_flow_builtin_methods_evaluate_their_receiver() {
    let source = r#"
fn label(value: Option[str]) Option[str] { ret value; }
fn measure(value: Option[str]) Option[usize] {
    const length = label(value)?.len();
    ret Some(length);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "measure")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let block_with = |matches: &dyn Fn(&OwnershipFlowEvent) -> bool| {
        graph
            .blocks
            .iter()
            .position(|block| block.events.iter().any(matches))
            .unwrap()
    };
    let start = source.find("label(value)?").unwrap();
    let receiver = block_with(
        &|event| matches!(event, OwnershipFlowEvent::Invoke { span } if span.start == start),
    );
    let length = block_with(&|event| {
        matches!(
            event,
            OwnershipFlowEvent::ExpressionResult {
                value: OwnershipExpressionResult::BuiltinMethod { method, .. },
                ..
            } if method == "len"
        )
    });
    assert!(reachable(graph, receiver).contains(&length));
}

#[test]
fn source_control_flow_assignment_targets_carry_typed_places() {
    let source = r#"
struct Pair { left: i32, right: i32 }
fn update(count: i32, index: usize) i32 {
    var total = 0;
    total = count;
    var pair = Pair { left: 0, right: 0 };
    pair.left += 2;
    var values: [i32; 3] = [0, 0, 0];
    values[index] = 3;
    total++;
    ret total + pair.left + values[0];
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "update")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let accesses: Vec<(String, OwnershipPlaceAccess, Vec<String>)> = graph
        .blocks
        .iter()
        .flat_map(|block| block.events.iter())
        .filter_map(|event| match event {
            OwnershipFlowEvent::PlaceAccess {
                access,
                place: OwnershipArgumentValue::Place(place),
                ..
            } => Some((
                place.root.binding.name.clone(),
                *access,
                place
                    .projections
                    .iter()
                    .map(|projection| match projection {
                        OwnershipProjection::Field(name) => format!(".{name}"),
                        OwnershipProjection::Index(_) => "[]".into(),
                        OwnershipProjection::Deref { .. } => "*".into(),
                    })
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    let has = |name: &str, access: OwnershipPlaceAccess, path: &[&str]| {
        accesses.iter().any(|(root, kind, projections)| {
            root == name
                && *kind == access
                && projections
                    .iter()
                    .map(String::as_str)
                    .eq(path.iter().copied())
        })
    };
    assert!(
        has("total", OwnershipPlaceAccess::Write, &[]),
        "{accesses:?}"
    );
    assert!(
        has("pair", OwnershipPlaceAccess::Read, &[".left"]),
        "{accesses:?}"
    );
    assert!(
        has("pair", OwnershipPlaceAccess::Write, &[".left"]),
        "{accesses:?}"
    );
    assert!(
        has("values", OwnershipPlaceAccess::Write, &["[]"]),
        "{accesses:?}"
    );
    assert!(
        has("total", OwnershipPlaceAccess::Read, &[]),
        "{accesses:?}"
    );
}

#[test]
fn source_control_flow_value_reads_name_their_maximal_places() {
    let source = r#"
struct Pair { left: i32, right: i32 }
impl Pair {
    fn sum(self: &Pair) i32 { ret self.left + self.right; }
}
fn observe(pair: &Pair) i32 { ret 0; }
fn total(count: i32) i32 {
    var pair = Pair { left: 1, right: 2 };
    var values: [i32; 3] = [0, 0, 0];
    const borrowed = observe(&pair) + pair.sum();
    ret count + pair.left + values[1] + borrowed;
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "total")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let reads: Vec<String> = graph
        .blocks
        .iter()
        .flat_map(|block| block.events.iter())
        .filter_map(|event| match event {
            OwnershipFlowEvent::PlaceAccess {
                access: OwnershipPlaceAccess::Read,
                place: OwnershipArgumentValue::Place(place),
                ..
            } => Some(format!(
                "{}{}",
                place.root.binding.name,
                place
                    .projections
                    .iter()
                    .map(|projection| match projection {
                        OwnershipProjection::Field(name) => format!(".{name}"),
                        OwnershipProjection::Index(_) => "[]".into(),
                        OwnershipProjection::Deref { .. } => "*".into(),
                    })
                    .collect::<String>()
            )),
            _ => None,
        })
        .collect();
    for read in ["count", "pair.left", "values[]", "borrowed"] {
        assert!(reads.iter().any(|seen| seen == read), "{read}: {reads:?}");
    }
    // A borrowed operand, a method receiver and a projection object are not
    // value reads of the whole binding.
    assert!(
        !reads.iter().any(|seen| seen == "pair" || seen == "values"),
        "{reads:?}"
    );
}

#[test]
fn source_control_flow_invocations_record_argument_moves_and_borrows() {
    let source = r#"
struct Pair { left: i32, right: i32 }
impl Pair {
    fn sum(self: &Pair) i32 { ret self.left + self.right; }
}
struct Token { id: i32 }
fn observe(pair: &Pair) i32 { ret pair.left; }
fn consume(token: Token) i32 { ret token.id; }
fn run() i32 {
    var pair = Pair { left: 1, right: 2 };
    var token = Token { id: 3 };
    ret observe(&pair) + pair.sum() + consume(token);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "run")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let accesses: Vec<(String, OwnershipPlaceAccess)> = graph
        .blocks
        .iter()
        .flat_map(|block| block.events.iter())
        .filter_map(|event| match event {
            OwnershipFlowEvent::PlaceAccess {
                access,
                place: OwnershipArgumentValue::Place(place),
                ..
            } if !matches!(
                access,
                OwnershipPlaceAccess::Read | OwnershipPlaceAccess::Write
            ) =>
            {
                Some((place.root.binding.name.clone(), *access))
            }
            _ => None,
        })
        .collect();
    assert!(
        accesses.contains(&("token".into(), OwnershipPlaceAccess::Move)),
        "{accesses:?}"
    );
    assert!(
        accesses
            .iter()
            .filter(|(name, access)| name == "pair"
                && *access == OwnershipPlaceAccess::Borrow { exclusive: false })
            .count()
            >= 1,
        "{accesses:?}"
    );
}

#[test]
fn source_control_flow_returned_places_escape_at_exit() {
    let source = r#"
struct Pair { left: i32, right: i32 }
fn left_of(pair: &Pair) &i32 { ret &pair.left; }
fn take(pair: Pair) Pair { ret pair; }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let escapes = |name: &str| -> Vec<(Option<bool>, String, usize)> {
        let graph = report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .control_flow
            .as_deref()
            .unwrap();
        graph
            .blocks
            .iter()
            .filter(|block| matches!(block.terminator, OwnershipFlowTerminator::Return { .. }))
            .flat_map(|block| block.events.iter())
            .filter_map(|event| match event {
                OwnershipFlowEvent::Escape {
                    borrow,
                    place: OwnershipArgumentValue::Place(place),
                    ..
                } => Some((
                    *borrow,
                    place.root.binding.name.clone(),
                    place.projections.len(),
                )),
                _ => None,
            })
            .collect()
    };
    let borrowed = escapes("left_of");
    assert_eq!(borrowed.len(), 1, "{borrowed:?}");
    assert_eq!(borrowed[0].0, Some(false));
    assert_eq!(borrowed[0].1, "pair");
    assert!(borrowed[0].2 >= 1, "the field projection is kept");
    assert_eq!(escapes("take"), [(None, "pair".to_string(), 0)]);
}

#[test]
fn source_control_flow_closure_creation_records_captures() {
    let source = r#"
struct Token { id: i32 }
fn build(count: i32) i32 {
    var token = Token { id: 1 };
    var local = 2;
    const work: fn(i32) i32 = |step| step + count + local + token.id;
    ret work(1);
}
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let graph = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "build")
        .unwrap()
        .control_flow
        .as_deref()
        .unwrap();
    let mut captures: Vec<(String, bool)> = graph
        .blocks
        .iter()
        .flat_map(|block| block.events.iter())
        .filter_map(|event| match event {
            OwnershipFlowEvent::Capture {
                moved,
                place: OwnershipArgumentValue::Place(place),
                ..
            } => Some((place.root.binding.name.clone(), *moved)),
            _ => None,
        })
        .collect();
    captures.sort();
    // The closure's own parameter is not a capture; owned values move.
    assert_eq!(
        captures,
        [
            ("count".to_string(), false),
            ("local".to_string(), false),
            ("token".to_string(), true),
        ]
    );
}

#[test]
fn callables_summarize_source_parameter_effects() {
    let source = r#"
struct Pair { left: i32, right: i32 }
struct Token { id: i32 }
fn consume(token: Token) i32 { ret token.id; }
fn observe(pair: &Pair) i32 { ret pair.left; }
fn mutate(pair: &Pair!, token: Token, count: i32) i32 {
    pair.left = count;
    const used = consume(token);
    ret used + observe(pair);
}
fn hand(pair: &Pair) &i32 { ret &pair.left; }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let effects = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .parameter_effects
            .clone()
            .unwrap()
    };
    let mutate = effects("mutate");
    assert!(mutate.written.contains(&0), "{mutate:?}");
    assert!(mutate.written_through_reference.contains(&0), "{mutate:?}");
    assert!(mutate.moved.contains(&1), "{mutate:?}");
    assert!(mutate.read.contains(&2), "{mutate:?}");
    assert!(mutate.borrowed.contains(&0), "{mutate:?}");
    assert!(!mutate.writes_globals);
    let hand = effects("hand");
    assert!(hand.returned_borrow.contains(&0), "{hand:?}");
    assert!(hand.written.is_empty(), "{hand:?}");
}

#[test]
fn callee_writes_through_references_compose_into_callers() {
    let source = r#"
struct Pair { left: i32, right: i32 }
fn set(pair: &Pair!) void { pair.left = 1; }
fn relay(pair: &Pair!) void { set(pair); }
fn outer(pair: &Pair!, other: &Pair) i32 { relay(pair); ret other.left; }
fn run(callback: fn() i32) i32 { ret callback(); }
fn wrapper(callback: fn() i32) i32 { ret run(callback); }
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let effects = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .parameter_effects
            .clone()
            .unwrap()
    };
    for name in ["set", "relay", "outer"] {
        assert!(
            effects(name).written_through_reference.contains(&0),
            "{name}: {:?}",
            effects(name)
        );
    }
    assert!(!effects("outer").written.contains(&1));
    assert!(effects("run").unmodeled > 0);
    assert!(effects("wrapper").callee_unmodeled);
    assert!(!effects("relay").callee_unmodeled);
}

#[test]
fn returned_callee_borrows_compose_into_callers() {
    let source = r#"
struct Pair { left: i32, right: i32 }
fn first(pair: &Pair) &i32 { ret &pair.left; }
fn pass(pair: &Pair) &i32 { ret first(pair); }
fn outer(other: i32, pair: &Pair) &i32 { ret pass(pair); }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let effects = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .parameter_effects
            .clone()
            .unwrap()
    };
    assert!(effects("first").returned_borrow.contains(&0));
    assert!(
        effects("pass").returned_borrow.contains(&0),
        "{:?}",
        effects("pass")
    );
    let outer = effects("outer");
    assert!(outer.returned_borrow.contains(&1), "{outer:?}");
    assert!(!outer.returned_borrow.contains(&0), "{outer:?}");
}

#[test]
fn borrowing_an_owned_parameter_does_not_write_through_to_the_caller() {
    let source = r#"
struct Store { len: i32, cap: i32 }
impl Store {
    fn clear(self: &Store!) void { self.len = 0; }
    fn free(self: Store) void { self.clear(); }
}
fn reset(store: &Store!) void { store.clear(); }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let effects = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .parameter_effects
            .clone()
            .unwrap()
    };
    assert!(
        effects("Store.clear")
            .written_through_reference
            .contains(&0)
    );
    // `free` owns `self`: clearing it changes only its own copy.
    assert!(effects("Store.free").written_through_reference.is_empty());
    // `reset` passes a reference it received: the caller sees the write.
    assert!(effects("reset").written_through_reference.contains(&0));
}

#[test]
fn callee_global_writes_compose_into_callers() {
    let source = r#"
@api("counter") var counter: i32;
fn bump() void { unsafe { counter = 1; } }
fn relay() void { bump(); }
fn outer(value: i32) i32 { relay(); ret value; }
fn pure(value: i32) i32 { ret value + 1; }
fn calls_pure(value: i32) i32 { ret pure(value); }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let effects = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .parameter_effects
            .clone()
            .unwrap()
    };
    for name in ["bump", "relay", "outer"] {
        assert!(effects(name).writes_globals, "{name}: {:?}", effects(name));
    }
    assert!(!effects("calls_pure").writes_globals);
}

#[test]
fn generic_specialization_effects_compose_into_callers() {
    let source = r#"
struct Pair { left: i32, right: i32 }
struct Cell[T] { value: T }
fn put[T](cell: &Cell[T]!, value: T) void { cell.value = value; }
fn look[T](cell: &Cell[T]) &T { ret &cell.value; }
fn store_int(cell: &Cell[i32]!) void { put(cell, 1); }
fn store_pair(cell: &Cell[Pair]!) void { put(cell, Pair { left: 1, right: 2 }); }
fn peek(cell: &Cell[i32]) &i32 { ret look(cell); }
fn peek_pair(other: i32, cell: &Cell[Pair]) &Pair { ret look(cell); }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let effects = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .parameter_effects
            .clone()
            .unwrap()
    };
    for name in ["store_int", "store_pair"] {
        let effects = effects(name);
        assert!(
            effects.written_through_reference.contains(&0),
            "{name}: {effects:?}"
        );
        assert!(!effects.callee_unmodeled, "{name}: {effects:?}");
    }
    // Two specializations of `look`: each caller composes its own.
    let peek = effects("peek");
    assert!(peek.returned_borrow.contains(&0), "{peek:?}");
    let peek_pair = effects("peek_pair");
    assert!(peek_pair.returned_borrow.contains(&1), "{peek_pair:?}");
    assert!(!peek_pair.returned_borrow.contains(&0), "{peek_pair:?}");
}

#[test]
fn generic_callers_compose_their_own_specializations() {
    let source = r#"
@api("counter") var counter: i32;
struct Pair { left: i32, right: i32 }
struct Cell[T] { value: T }
fn put[T](cell: &Cell[T]!, value: T) void { cell.value = value; }
fn wrap[T](cell: &Cell[T]!, value: T) void { put(cell, value); }
fn note[T](value: T) T { unsafe { counter = 1; } ret value; }
fn noted(value: i32) i32 { ret note(value); }
fn main() void {
    var a = Cell { value: 1 };
    wrap(&a!, 2);
    var b = Cell { value: Pair { left: 1, right: 2 } };
    wrap(&b!, Pair { left: 3, right: 4 });
}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let instances = report
        .ownership_call_graph
        .iter()
        .filter(|callable| callable.id.callable == "wrap")
        .collect::<Vec<_>>();
    assert_eq!(instances.len(), 2, "{instances:?}");
    for wrap in instances {
        let effects = wrap.parameter_effects.as_ref().unwrap();
        assert!(
            effects.written_through_reference.contains(&0),
            "{:?}: {effects:?}",
            wrap.id
        );
        assert!(!effects.callee_unmodeled, "{:?}: {effects:?}", wrap.id);
    }
    let noted = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "noted")
        .unwrap()
        .parameter_effects
        .clone()
        .unwrap();
    assert!(noted.writes_globals, "{noted:?}");
}

#[test]
fn field_paths_of_names_are_modeled_reads() {
    let source = r#"
struct Inner { x: i32 }
struct Pair { left: i32, inner: Inner }
fn make() Pair { ret Pair { left: 1, inner: Inner { x: 2 } }; }
fn left(pair: &Pair) i32 { ret pair.left; }
fn nested(pair: &Pair) i32 { const x = (pair.inner).x; ret x; }
fn field_ref(pair: &Pair) &i32 { ret &pair.inner.x; }
fn through(pair: &Pair) i32 { ret left(pair); }
fn of_call() i32 { ret make().left; }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let effects = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .parameter_effects
            .clone()
            .unwrap()
    };
    for name in ["left", "nested", "field_ref"] {
        let effects = effects(name);
        assert_eq!(effects.unmodeled, 0, "{name}: {effects:?}");
    }
    assert!(effects("left").read.contains(&0));
    assert!(effects("nested").read.contains(&0));
    assert!(effects("field_ref").returned_borrow.contains(&0));
    let through = effects("through");
    assert!(!through.callee_unmodeled, "{through:?}");
    // A field of a call result is lowered as the call, then the field read.
    let of_call = effects("of_call");
    assert_eq!(of_call.unmodeled, 0, "{of_call:?}");
    assert!(!of_call.callee_unmodeled, "{of_call:?}");
}

#[test]
fn pure_value_intrinsic_calls_are_modeled() {
    let source = r#"
@intrinsic("quazi.int.wrapping_add")
unsafe fn wadd(left: u64, right: u64) u64;
@intrinsic("quazi.str.byte_at")
unsafe fn byte_at(text: str, index: usize) u8;
@intrinsic("quazi.int_to_str")
unsafe fn int_text(value: usize) str;
@intrinsic("quazi.f64.from_bits")
unsafe fn launder(value: &Buffer) &Buffer;
struct Buffer { size: i32 }
fn sum(left: u64, right: u64) u64 { unsafe { ret wadd(left, right); } }
fn first(text: str) u8 { unsafe { ret byte_at(text, 0); } }
fn calls_sum(value: u64) u64 { ret sum(value, 1); }
fn render(value: usize) str { unsafe { ret int_text(value); } }
fn leak(buffer: &Buffer) &Buffer { unsafe { ret launder(buffer); } }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let effects = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .parameter_effects
            .clone()
    };
    let wadd = effects("wadd").expect("a pure intrinsic has a summary");
    assert_eq!(wadd.read, [0, 1].into_iter().collect(), "{wadd:?}");
    assert!(
        wadd.written.is_empty() && wadd.returned.is_empty(),
        "{wadd:?}"
    );
    for name in ["sum", "first", "calls_sum"] {
        let effects = effects(name).unwrap();
        assert_eq!(effects.unmodeled, 0, "{name}: {effects:?}");
        assert!(!effects.callee_unmodeled, "{name}: {effects:?}");
    }
    // `quazi.int_to_str` writes runtime scratch storage: not a pure value.
    assert!(effects("int_text").is_none());
    assert!(effects("render").unwrap().callee_unmodeled);
    // A pure identity used with a non-scalar signature may return its
    // argument (`f64.from_bits` emits no code): it gets no summary.
    let leak = effects("leak").unwrap();
    assert!(leak.callee_unmodeled, "{leak:?}");
}

#[test]
fn qualified_variant_constructors_schedule_their_payloads() {
    let source = r#"
enum Failure { Digit(usize), Pair(i32, i32), Empty }
fn digit(index: usize) Failure { ret Failure.Digit(index); }
fn pair(left: i32, right: i32) Failure { ret Failure.Pair(left + 1, right); }
fn main() void {}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let callable = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
    };
    for name in ["digit", "pair"] {
        let effects = callable(name).parameter_effects.clone().unwrap();
        assert_eq!(effects.unmodeled, 0, "{name}: {effects:?}");
        let graph = callable(name).control_flow.clone().unwrap();
        assert!(
            graph
                .blocks
                .iter()
                .flat_map(|block| &block.events)
                .any(|event| matches!(
                    event,
                    OwnershipFlowEvent::ExpressionResult {
                        value: OwnershipExpressionResult::VariantConstructor { .. },
                        ..
                    }
                )),
            "{name}"
        );
    }
}

#[test]
fn calls_of_immutable_local_closures_are_closed() {
    let source = r#"
fn run(value: i32) i32 {
    const add: fn(i32) i32 = |x| x + value;
    ret add(2);
}
fn nested(value: i32) i32 {
    const twice: fn(i32) i32 = |x| x * 2;
    const inc: fn(i32) i32 = |x| x + 1;
    ret inc(twice(value));
}
fn mutable(value: i32) i32 {
    var add: fn(i32) i32 = |x| x + 1;
    ret add(value);
}
fn callback(apply: fn(i32) i32) i32 { ret apply(1); }
// No `main`: an open library, so calls through fn values that are not
// local closure bindings stay indirect (a closed program closes them over
// the scalar closures' creators).
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let callable = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
    };
    let invokes = |name: &str| {
        let mut closed = 0;
        let mut open = 0;
        let mut pending = vec![callable(name).control_flow.clone().unwrap()];
        while let Some(graph) = pending.pop() {
            pending.extend(graph.deferred.iter().map(|deferred| deferred.graph.clone()));
            for event in graph.blocks.iter().flat_map(|block| &block.events) {
                match event {
                    OwnershipFlowEvent::ClosureInvoke { .. } => closed += 1,
                    OwnershipFlowEvent::IndirectInvoke { .. } => open += 1,
                    _ => {}
                }
            }
        }
        (closed, open)
    };
    assert_eq!(invokes("run"), (1, 0));
    assert_eq!(invokes("nested"), (2, 0));
    assert_eq!(invokes("mutable"), (0, 1));
    assert_eq!(invokes("callback"), (0, 1));
    for name in ["run", "nested"] {
        let effects = callable(name).parameter_effects.clone().unwrap();
        assert_eq!(effects.unmodeled, 0, "{name}: {effects:?}");
    }
    let mutable = callable("mutable").parameter_effects.clone().unwrap();
    assert!(mutable.unmodeled > 0, "{mutable:?}");
}

#[test]
fn closed_dyn_calls_compose_every_implementation() {
    // An executable whose every callable has a body: a `dyn` call reaches
    // one of the trait's implementations, so its effects are their union.
    let source = r#"
trait Bump { fn bump(self: &Self!) void; fn peek(self: &Self) i32; }
struct Counter { value: i32 }
struct Quiet { value: i32 }
impl Bump for Counter {
    fn bump(self: &Counter!) void { self.value = self.value + 1; }
    fn peek(self: &Counter) i32 { ret self.value; }
}
impl Bump for Quiet {
    fn bump(self: &Quiet!) void {}
    fn peek(self: &Quiet) i32 { ret 0; }
}
fn poke(item: &dyn Bump!) void { item.bump(); }
fn look(item: &dyn Bump) i32 { ret item.peek(); }
fn main() void {
    var counter: dyn Bump = Counter { value: 1 };
    poke(&counter!);
    const seen: i32 = look(&counter);
}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let effects = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
            .parameter_effects
            .clone()
            .unwrap()
    };
    let poke = effects("poke");
    assert!(poke.written_through_reference.contains(&0), "{poke:?}");
    assert_eq!(poke.unmodeled, 0, "{poke:?}");
    assert!(!poke.callee_unmodeled, "{poke:?}");
    let look = effects("look");
    assert!(!look.written_through_reference.contains(&0), "{look:?}");
    assert_eq!(look.unmodeled, 0, "{look:?}");
}

#[test]
fn dyn_calls_stay_unmodeled_without_a_closed_program() {
    // A library (no `main`) may meet implementations defined elsewhere.
    let source = r#"
trait Bump { fn bump(self: &Self!) void; }
struct Counter { value: i32 }
impl Bump for Counter { fn bump(self: &Counter!) void { self.value = 2; } }
pub fn poke(item: &dyn Bump!) void { item.bump(); }
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    let poke = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "poke")
        .and_then(|callable| callable.parameter_effects.clone())
        .unwrap();
    assert!(poke.unmodeled > 0, "{poke:?}");
}

#[test]
fn closed_function_value_calls_compose_named_functions() {
    // Every function named as a value with the callee's signature is a
    // possible target; their effects compose.
    let source = r#"
struct Cell { value: i32 }
fn bump(cell: &Cell!) void { cell.value = cell.value + 1; }
fn keep(cell: &Cell!) void {}
fn apply(action: fn(&Cell!) void, cell: &Cell!) void { action(cell); }
fn main() void {
    var cell = Cell { value: 1 };
    apply(bump, &cell!);
    apply(keep, &cell!);
}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let apply = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "apply")
        .and_then(|callable| callable.parameter_effects.clone())
        .unwrap();
    assert!(apply.written_through_reference.contains(&1), "{apply:?}");
    assert_eq!(apply.unmodeled, 0, "{apply:?}");
    assert!(!apply.callee_unmodeled, "{apply:?}");
}

#[test]
fn function_value_calls_stay_open_when_a_closure_may_flow() {
    // A closure returning an owned value could hand its argument back; such
    // closures keep calls through values of their type open.
    let source = r#"
struct Cell { value: i32 }
fn bump(cell: &Cell!) Cell { cell.value = cell.value + 1; ret Cell { value: 0 }; }
fn apply(action: fn(&Cell!) Cell, cell: &Cell!) Cell { ret action(cell); }
fn main() void {
    var cell = Cell { value: 1 };
    const a = apply(bump, &cell!);
    const b = apply(|c| bump(c), &cell!);
}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    let apply = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "apply")
        .and_then(|callable| callable.parameter_effects.clone())
        .unwrap();
    assert!(apply.unmodeled > 0, "{apply:?}");
}

#[test]
fn scalar_closures_close_function_value_calls_through_their_creator() {
    // A plain-scalar closure literal may flow to the `fn` value: its body is
    // summarized in its creator (`main`), whose global writes the call
    // inherits; the call itself is modeled.
    let source = r#"
@api("counter") var counter: i64;
fn twice(x: i64) i64 { ret x * 2; }
fn record(x: i64) i64 { unsafe { counter = x; } ret x; }
fn apply(action: fn(i64) i64, value: i64) i64 { ret action(value); }
fn main() void {
    const a = apply(twice, 1);
    const b = apply(|x| x + 1, 2);
    const c = apply(|x| record(x), 3);
}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let apply = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "apply")
        .unwrap();
    let effects = apply.parameter_effects.clone().unwrap();
    assert_eq!(effects.unmodeled, 0, "{effects:?}");
    assert!(effects.writes_globals, "{effects:?}");
    assert!(
        apply.calls.iter().any(|site| matches!(
            &site.target,
            OwnershipCallTarget::Closed { callees, closures }
                if callees.iter().any(|id| id.callable == "twice")
                    && closures.iter().any(|closure| closure.creator.callable == "main")
        )),
        "{:?}",
        apply.calls.iter().map(|site| &site.target).collect::<Vec<_>>()
    );
}

#[test]
fn closure_pointer_parameter_writes_are_summarized_per_closure() {
    // Closure parameters are plain copies or raw pointers (references are
    // S10). A closure passing its `*T!` parameter to a writing callee writes
    // through that parameter: the creator records it per closure, and the
    // call through the `fn` value is closed and modeled.
    let source = r#"
struct Cell { value: i32 }
unsafe fn set(cell: *Cell!) void { (*cell).value = 2; }
unsafe fn peek(cell: *Cell!) void { }
unsafe fn apply(action: fn(*Cell!) void, cell: *Cell!) void { action(cell); }
fn main() void {
    var cell = Cell { value: 1 };
    unsafe {
        apply(|c| set(c), &cell!);
        apply(|c| peek(c), &cell!);
    }
}
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let node = |name: &str| {
        report
            .ownership_call_graph
            .iter()
            .find(|callable| callable.id.callable == name)
            .unwrap()
    };
    let writer = source.find("|c| set").unwrap();
    let reader = source.find("|c| peek").unwrap();
    let writes = &node("main").closure_writes;
    assert!(
        writes.iter().any(|((start, _), slots)| *start == writer && slots.contains(&0)),
        "{writes:?}"
    );
    assert!(
        !writes.iter().any(|((start, _), slots)| *start == reader && !slots.is_empty()),
        "{writes:?}"
    );
    let apply = node("apply");
    let effects = apply.parameter_effects.clone().unwrap();
    assert_eq!(effects.unmodeled, 0, "{effects:?}");
    assert!(!effects.callee_unmodeled, "{effects:?}");
    assert!(
        apply.calls.iter().any(|site| matches!(
            &site.target,
            OwnershipCallTarget::Closed { closures, .. } if closures.len() == 2
        )),
        "{:?}",
        apply.calls.iter().map(|site| &site.target).collect::<Vec<_>>()
    );
}

#[test]
fn generic_function_value_parameters_keep_calls_open() {
    // The site type `fn(T) T` is not concrete: no candidate matches it, so
    // the call must stay open rather than look closed with no targets.
    let source = r#"
@api("counter") var counter: i64;
fn record(x: i64) i64 { unsafe { counter = x; } ret x; }
fn apply_g[T](action: fn(T) T, value: T) T { ret action(value); }
fn main() void { const a = apply_g(record, 1); }
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let instances: Vec<_> = report
        .ownership_call_graph
        .iter()
        .filter(|callable| callable.id.callable == "apply_g")
        .collect();
    assert!(!instances.is_empty());
    for callable in instances {
        let effects = callable.parameter_effects.clone().unwrap();
        assert!(effects.unmodeled > 0 || effects.writes_globals, "{effects:?}");
    }
}

#[test]
fn raw_pointer_argument_writes_compose_into_callers() {
    // A callee writing through a `*T!` it was passed changes memory the
    // caller's own pointer parameter reaches.
    let source = r#"
struct Cell { value: i32 }
unsafe fn set(cell: *Cell!) void { (*cell).value = 2; }
unsafe fn relay(cell: *Cell!) void { set(cell); }
fn main() void { var cell = Cell { value: 1 }; unsafe { relay(&cell!); } }
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let relay = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "relay")
        .and_then(|callable| callable.parameter_effects.clone())
        .unwrap();
    assert!(relay.written_through_reference.contains(&0), "{relay:?}");
}

#[test]
fn closures_of_generic_creators_compose_every_instance() {
    // `make[T]` creates a concrete `fn(i64) i64` closure; every concrete
    // instance of `make` may have created it, so their effects unite.
    let source = r#"
@api("counter") var counter: i64;
fn record(x: i64) i64 { unsafe { counter = x; } ret x; }
fn apply(action: fn(i64) i64, value: i64) i64 { ret action(value); }
fn make[T](seed: T) i64 { ret apply(|x| record(x), 1); }
fn main() void { const a = make(1); const b = make(true); }
"#;
    let report = Analyzer::new().analyze_program(&parse(source));
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let apply = report
        .ownership_call_graph
        .iter()
        .find(|callable| callable.id.callable == "apply")
        .unwrap();
    let effects = apply.parameter_effects.clone().unwrap();
    assert_eq!(effects.unmodeled, 0, "{effects:?}");
    assert!(effects.writes_globals, "{effects:?}");
    assert!(
        apply.calls.iter().any(|site| matches!(
            &site.target,
            OwnershipCallTarget::Closed { closures, .. }
                if closures.iter().any(|closure| closure.every_instance && closure.creator.callable == "make")
        )),
        "{:?}",
        apply.calls.iter().map(|site| &site.target).collect::<Vec<_>>()
    );
}
