"""Expression evaluation through the native request and checkpoint interfaces."""
import pytest

from frontend.computation_ir import lower_program
from frontend.computation_ir.rust_bridge import find_binary, run_ir
from frontend.language_surface import parse

pytestmark = pytest.mark.skipif(find_binary() is None, reason="native host required")


def calculation(expr, declarations=""):
    return lower_program(parse(f"""module Expressions {{
 {declarations}
 calculation A {{
  result = {expr}
 }}
}}"""))


def test_exact_limits_and_nearest_source():
    program = calculation("1 + 2 * 3")
    root = program["functions"][0]["blocks"][0]["terminator"]["value"]
    root["source_span"] = {"line": 2, "column": 1}
    inner = root["right"]["source_span"] = {"line": 3, "column": 7}
    legacy = run_ir(program).metadata["runtime_metrics"]
    assert "expression_steps" not in legacy and "peak_expression_depth" not in legacy
    result = run_ir(program, limits=dict(max_vm_instructions=1, max_expression_depth=3,
                                         max_expression_steps=5))
    assert result.calculation_results == {"A": 7}
    metrics = result.metadata["runtime_metrics"]
    assert metrics["expression_steps"] == 5 and metrics["peak_expression_depth"] == 3
    assert metrics["vm_instructions_charged"] == 1
    for limit, code in [({"max_expression_depth": 2}, "RT-BUDGET-004"),
                        ({"max_expression_steps": 4}, "RT-BUDGET-005")]:
        error = run_ir(program, limits=limit)
        assert error.error_code == code
        assert error.diagnostic["source_location"] == inner


@pytest.mark.parametrize("expr, expected", [("false && Side()", False), ("true || Side()", True)])
def test_skipped_operands_are_free(expr, expected):
    program = calculation(expr, """fn Side() -> bool {
  print(1)
  return true
 }""")
    result = run_ir(program, limits={"max_expression_steps": 2})
    assert result.calculation_results == {"A": expected}
    assert not result.console_output
    assert result.metadata["runtime_metrics"]["expression_steps"] == 2


def test_each_filter_row_charges_its_predicate():
    program = calculation("relation.count(relation.filter([Row { value: 2 }, Row { value: 3 }], row.value > 2))",
                          "struct Row {\n value: int\n }")
    # count, filter, array, two struct/constant pairs, then four nodes per row.
    result = run_ir(program, limits={"max_expression_steps": 15})
    assert result.calculation_results == {"A": 1}, result.error_message
    assert result.metadata["runtime_metrics"]["expression_steps"] == 15
    assert run_ir(program, limits={"max_expression_steps": 14}).error_code == "RT-BUDGET-005"


def test_checkpoint_replay_does_not_recharge_or_repeat_arguments(tmp_path):
    program = calculation("Add(Mark(1), Mark(2))", """fn Mark(n: int) -> int {
  print(n)
  return n + 1
 }
 fn Add(x: int, y: int) -> int { return x + y }""")

    def run(limit, **checkpoint):
        return run_ir(program, cwd=tmp_path, checkpoint=checkpoint or None,
                      limits=dict(max_expression_steps=limit, max_expression_depth=3,
                                  max_managed_bytes=100000, max_output_bytes=100000))

    # Five nodes in the caller and three in each of the three return expressions,
    # plus one print call and its argument in each Mark.
    whole = run(18)
    assert whole.calculation_results == {"A": 5}, whole.error_message
    assert whole.metadata["runtime_metrics"]["expression_steps"] == 18
    assert [entry["message"] for entry in whole.console_output] == ["1", "2"]
    for limit in (18, 17):
        base, delta = f"base{limit}", f"delta{limit}"
        assert run(limit, output=base, after_steps=2).ok
        saved = run(limit, resume=base, output=delta, after_steps=2, incremental=True)
        assert saved.metadata["checkpoint"]["generation"] == 1
        resumed = run(limit, resume=delta)
        if limit == 18:
            assert resumed.metadata == whole.metadata
            assert resumed.console_output == whole.console_output
            assert resumed.calculation_results == whole.calculation_results
        else:
            assert resumed.error_code == "RT-BUDGET-005"
