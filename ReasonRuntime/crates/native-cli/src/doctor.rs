use super::*;

pub fn check() -> Result<Value> {
    let mut tests = json!({});
    for (name, expr, expected) in [
        ("scalar", "6 * 7", json!(42)),
        (
            "tensor",
            "tensor.scalar(tensor.sum(tensor.create([1.0,2.0])))",
            json!(3.0),
        ),
        (
            "autograd",
            "tensor.scalar(tensor.grad(tensor.multiply(w,w),[w])[0])",
            json!(6.0),
        ),
        (
            "graph",
            "graph.summarize([],[],[0],0,0,1,100).status",
            json!("UNKNOWN"),
        ),
    ] {
        let setup = if name == "autograd" {
            "    let w = tensor.parameter(tensor.create(3.0))\n"
        } else {
            ""
        };
        let source = format!(
            "module Probe {{\n  calculation Answer {{\n{setup}    result = {expr}\n  }}\n}}\n"
        );
        let program = compiler::compile(&source, true).map_err(diagnostic)?;
        let req =
            compiler::execution_request(program, None, "{}", false, false).map_err(diagnostic)?;
        verify(&req, &expected, name)?;
        tests[name] = json!("PASS");
    }
    let program = compiler::compile(include_str!("../../../../benchmarks/models/mlp.rsn"), true)
        .map_err(diagnostic)?;
    let req=compiler::request(program,"Decide",r#"{"subject":"a","revision":1,"facts":[{"id":"obs","subject":"a","revision":1,"positive":true}]}"#,false,false).map_err(diagnostic)?;
    verify(&req, &json!("VERIFIED"), "reasoning")?;
    tests["reasoning"] = json!("PASS");
    Ok(
        json!({"ok":true,"status":"PASS","compiler":"rust","runtime":"rust","backend":"cpu","python_required":false,"external_runtime_required":false,"self_tests":tests}),
    )
}
fn verify(req: &Value, expected: &Value, name: &str) -> Result<()> {
    let result = serde_json::to_value(host::run_request(req, None)).map_err(usage)?;
    let value = if name == "reasoning" {
        &result["calculation_results"]["fn.Mlp::Decide"]["fields"]["status"]
    } else {
        &result["calculation_results"]["Answer"]
    };
    if result["ok"] != true || value != expected {
        return Err(error(3, "CLI-SELFTEST", format!("{name}: {result}")));
    }
    Ok(())
}
