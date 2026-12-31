"""The 13 blocking arena escapes of the Opus review rounds 4 to 10 (docs/reviews/ARENA_ESCAPES_CLASSIFICATION.md), as
tag sets of the generator (gen.py), and the backlog ids that the ledger cites.

Lane 111: the generator writes lexical forms only (no arena parameter, no handle value, no `@a`), so none of these tag sets is
producible any more and every reproducer under corpus/escapes is REJECT; the table stays as the record of the 13 escapes.

A generated program is counted as a REDISCOVERY of an escape when it is BUG_ASAN and its tags contain every tag of the
escape's set. The tags are routes the generator chose by random composition (a carrier, a skeleton, an argument
spelling); no seeded file is read. Limit (stated in the handoff): a tag set says the route was used, not that the
free happened through that route alone.
"""

# escape -> (required tags, one example reproducer under corpus/escapes)
KNOWN = {
    "R4-B1": ({"new_in", "new_in_cross"}, "r4_b1_newin_nonholder.cm"),
    "R4-B2": ({"at_fn"}, "r4_b2_at_launders_param.cm"),
    "R5-B1": ({"arena_params_2", "arg_order_mixed"}, "r5_b1_two_arena_params.cm"),
    "R6-B1": ({"shape_han", "block_result"}, "r6_b1_handle_leaves_block.cm"),
    "R6-B2": ({"at_fn", "handle_block_arg"}, "r6_b2_block_arg.cm"),
    "R7-B1": ({"wrap_handle"}, "r7_b1_param_no_region.cm"),
    "R7-B2": ({"at_param"}, "r7_b2_at_param_arg.cm"),
    "R8-B1": ({"is_not", "is_shadow"}, "r8_b1_isnot_binder.cm"),
    "R8-B2": ({"dup_param"}, "r8_b2_dup_param_names.cm"),
    "R9-B1": ({"question_in_arena", "try_block"}, "r9_b1_question_outer_try.cm"),
    "R9-B2": ({"at_unknown_name"}, "r9_b2_at_unknown_name.cm"),
    "R10-B1": ({"fn_question"}, "r10_b1_fn_question_pseudo.cm"),
    "R10-B2": ({"send", "handle_param_borrow"}, "r10_b2_borrow_param_arena.cm"),
}

# backlog ids per escape (B-623 and B-624 exist on main; the others are filed by lane 110 as B-680)
BACKLOG = {"R4-B1": "B-623", "R4-B2": "B-624", "R5-B1": "B-556"}
DEFAULT_BACKLOG = "B-680"


def matches(tags):
    """The escapes whose tag set is contained in `tags`."""
    t = set(tags)
    return sorted(k for k, (req, _) in KNOWN.items() if req <= t)
