"""Legacy CLI argument interpretation, including permissive edge cases."""
from pathlib import Path
import pytest
from toolchain.cli_args import option_value, path_arg


@pytest.mark.parametrize('args,expected', [
    ([], None),
    (['--json'], None),
    (['--out'], None),
    (['--out','a'], 'a'),
    (['--out','a','--out','b'], 'a'),
    (['--out','--json'], '--json'),
])
def test_option_value_keeps_first_occurrence(args,expected):
    assert option_value(args,'--out') == expected


@pytest.mark.parametrize('args,value_options,expected', [
    ([], ('--out',), None),
    (['--out'], ('--out',), None),
    (['--out','destination','source'], ('--out',), 'source'),
    (['--json','--skip-tests','source'], ('--out',), 'source'),
    (['--out','--json','source'], ('--out',), 'source'),
    (['--unknown','value','source'], ('--out',), 'value'),
    (['-relative'], ('--out',), '-relative'),
    (['--task','work','--status','VALIDATED','source'], ('--task','--status'), 'source'),
])
def test_path_arg_preserves_flag_and_value_consumption(args,value_options,expected):
    default = Path('default-root')
    assert path_arg(args,default,value_options=value_options) == (default if expected is None else Path(expected))


@pytest.mark.parametrize("args,source,entry", [
    (["--package", "x.rsn", "main.rsn", "Start"], "main.rsn", "Start"),
    (["Start", "main.rsn"], None, "Start"),
    (["-x.rsn", "--format", "json", "Start"], "-x.rsn", "Start"),
    (["--template", "a.rsn", "Start"], "a.rsn", "Start"),
    (["--inputs"], None, None),
])
def test_legacy_dispatch_positions(args, source, entry):
    from toolchain.__main__ import _positional_entry_arg, _source_file_arg

    assert _source_file_arg(args) == source
    assert _positional_entry_arg(args) == entry


@pytest.mark.parametrize("args", [
    ["agent-report"],
    ["agent-report", "--task", "sample", "--tests-passed", "8", "--json"],
    ["agent-protocol", "--json"],
    ["agent-protocol", "tests/fixtures/standalone_project"],
])
def test_legacy_and_dispatch_agent_output(args, capsys):
    from scripts import reason_cli
    from toolchain import agent_protocol_cmd

    root = Path(__file__).resolve().parents[2]
    expected = agent_protocol_cmd.run(args[0], args[1:], root)
    output = capsys.readouterr()
    assert reason_cli.main(args) == expected
    assert capsys.readouterr() == output
