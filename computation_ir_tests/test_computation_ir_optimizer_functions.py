"""The `optimizer.*` namespace: SGD, Momentum, and Adam/AdamW.

Implements the (previously deferred, per AGENTS.md's earlier
"Optimizers: Pending" note) Optimizer scope: `frontend/tensor/optimizers.py`
(language-surface recognition + validation), `TensorRuntime.call_optimizer`
(`frontend/tensor/runtime.py`, the numeric implementation both execution
engines share), the `call_optimizer` IR node consumed by both
`frontend.computation_ir.interpreter` and
`ReasonRuntime/crates/computation-ir/src/optimizer_dispatch.rs`.

Same differential pattern as every other `computation_ir_tests` parity
suite: lower once, run through both `interpret_program` and the Rust CLI,
assert `calculation_results` / error codes agree exactly. Rust
comparisons are skipped (not failed) if the binary isn't built.
"""

from __future__ import annotations

import math
import unittest

from computation_ir_tests.parity_support import SourceParityMixin, BINARY as _BINARY, python_outcome, rust_outcome

from frontend.computation_ir.rust_bridge import run_ir
from frontend.integrated_computation_runtime import execute_program
from frontend.language_surface import parse
from frontend.language_surface.parser import SurfaceSyntaxError


class OptimizerMathTests(SourceParityMixin, unittest.TestCase):
    def test_image_crop_flip_and_normalize(self):
        results, error = self.assert_parity("""
            module M {
                calculation Answer {
                    let x = tensor.create([[[[1.0,2.0,3.0],[4.0,5.0,6.0]]]],"f32")
                    let y = optimizer.training_image(x,1,5,1.0,0,1.0,2.0)
                    let crop = optimizer.training_image(x,7,3,0.5,1,1.0,2.0)
                    result = [tensor.to_array(tensor.flatten(y)),tensor.to_array(tensor.flatten(crop))]
                }
            }
        """)
        self.assertIsNone(error)
        self.assertEqual(results["Answer"][0], [1, 0.5, 0, 2.5, 2, 1.5])
        self.assertIn(-0.5, results["Answer"][1])

    def test_frozen_stats_and_schedule(self):
        results, error = self.assert_parity("""
            module M {
                calculation Answer {
                    let x = tensor.create([[[[1.0,3.0]]]],"f32")
                    let p = tensor.create([[2.0],[1.0]],"f32")
                    let stats = optimizer.running_stats(x,p,0.5)
                    let gamma = tensor.create([2.0],"f32")
                    let beta = tensor.create([1.0],"f32")
                    let w = tensor.ones([1,1,1,1],"f32")
                    let y = optimizer.inference_batch_norm(x,stats,gamma,beta,3.0)
                    let pair = optimizer.fold_batch_norm(w,stats,gamma,beta,beta,3.0)
                    let lr = optimizer.learning_rate(4,[4,7],[0.5,0.25,0.125])
                    let best = optimizer.save_best(x,"skip.rstensor",0.3,0.5)
                    result = [tensor.scalar(tensor.mean(y)),tensor.scalar(pair[0]),tensor.scalar(pair[1]),lr,best]
                }
            }
        """)
        self.assertIsNone(error)
        self.assertEqual(results["Answer"], [1, 1, 0, 0.25, 0.5])

    def test_invalid_schedule_and_image_parameters(self):
        for expr, code in (
            ("optimizer.learning_rate(0,[2,2],[0.5,0.4,0.2])", "OPT-003"),
            ("optimizer.learning_rate(0,[1],[0.5])", "OPT-003"),
            ("optimizer.running_stats(x,x,0.1)", "OPT-003"),
            ("optimizer.training_image(x,1,0,0.5,1,0.0,0.0)", "RNG-001"),
            ("optimizer.training_image(x,1,0,0.5,2,0.0,1.0)", "RNG-001"),
        ):
            with self.subTest(expr=expr):
                _, error = self.assert_parity("""
                    module M {
                        calculation Answer {
                            let x = tensor.ones([1,1,1,1],"f32")
                            result = EXPR
                        }
                    }
                """.replace("EXPR", expr))
                self.assertEqual(error, code)

    def test_training_normalization_and_dropout(self):
        results, error = self.assert_parity("""
            module M {
                calculation Answer {
                    let x = tensor.create([[1.0,2.0],[1.0,2.0]],"f32")
                    let scale = tensor.ones([2],"f32")
                    let shift = tensor.create([2.0,3.0],"f32")
                    let y = optimizer.training_batch_norm(x,scale,shift,0.00001)
                    let z = optimizer.training_dropout(y,7,1,0.0)
                    let mask = optimizer.training_dropout(x,7,8,0.5)
                    result = [tensor.to_array(tensor.flatten(z)),tensor.to_array(tensor.flatten(mask))]
                }
            }
        """)
        self.assertIsNone(error)
        y, mask = results["Answer"]
        self.assertEqual(y, [2, 3, 2, 3])
        self.assertTrue(all(v in (0, 2, 4) for v in mask))

    def test_counter_loader_permutation_and_flip(self):
        results, error = self.assert_parity("""
            module M {
                calculation Answer {
                    let order = optimizer.training_shuffle(17,42,2)
                    let images = tensor.create([[[[1.0,2.0,3.0],[4.0,5.0,6.0]]]],"f32")
                    let flipped = optimizer.training_augment(images,13,2,1.0,0.0)
                    let u = optimizer.training_uniform(11,42,7)
                    result = [tensor.to_array(order),tensor.to_array(tensor.flatten(flipped)),tensor.to_array(u)]
                }
            }
        """)
        self.assertIsNone(error)
        ids, flipped, uniform = results["Answer"]
        self.assertEqual(sorted(ids), list(range(17)))
        self.assertNotEqual(ids, sorted(ids))
        self.assertEqual(flipped, [3,2,1,6,5,4])
        self.assertTrue(all(0 <= x < 1 for x in uniform))

    def test_counter_loader_checks_stream_and_shape(self):
        for expr in ("optimizer.training_shuffle(0,1,0)", "optimizer.training_uniform(3,1,-1)",
                     "optimizer.training_uniform(2,4294967296,1)",
                     "optimizer.training_augment(x,1,2,0.5,0.0)"):
            with self.subTest(expr=expr):
                _, error = self.assert_parity("""
                    module M {
                        calculation Answer {
                            let x = tensor.ones([2,3],"f32")
                            result = EXPR
                        }
                    }
                """.replace("EXPR",expr))
                self.assertEqual(error,"RNG-001")

    def test_checkpoint_preserves_loader_and_random_stream(self):
        results, error = self.assert_parity("""
            module M {
                calculation Answer {
                    let a = tensor.ones([1],"f32")
                    let ids = tensor.create([2,0,1],"i64")
                    let packet = optimizer.training_checkpoint([a,a,a],17,[3,2,1,42,19],ids)
                    let s = optimizer.training_restore(packet)
                    let first = tensor.scalar(tensor.narrow(s[6],0,0,1))
                    result = [tensor.scalar(s[0]),tensor.scalar(s[1]),tensor.scalar(s[2]),tensor.scalar(s[3]),tensor.scalar(s[4]),tensor.scalar(s[5]),first,tensor.scalar(s[9])]
                }
            }
        """)
        self.assertIsNone(error)
        self.assertEqual(results["Answer"], [17,3,2,1,42,19,2,1])

    def test_invalid_loader_and_missing_worker(self):
        for expr, code in (
            ("optimizer.training_checkpoint([a,a,a],1,[1,0,1,1,0],ids)", "OPT-006"),
            ("optimizer.training_checkpoint([a,a,a],1,[1,3,1,1,0],valid)", "OPT-006"),
            ("optimizer.training_restore(optimizer.adamw_checkpoint([a,a,a],1))", "OPT-006"),
            ("optimizer.training_resume()", "OPT-007"),
        ):
            with self.subTest(expr=expr):
                _, error = self.assert_parity("""
                    module M {
                        calculation Answer {
                            let a = tensor.ones([1],"f32")
                            let ids = tensor.create([1,1],"i64")
                            let valid = tensor.create([1,0],"i64")
                            result = EXPR
                        }
                    }
                """.replace("EXPR", expr))
                self.assertEqual(error, code)

    def test_adamw_checkpoint_multiple_shapes(self):
        results, error = self.assert_parity("""
            module M {
                calculation Answer {
                    let a = tensor.ones([2,2],"f32")
                    let b = tensor.full([1],3.0,"f64")
                    let packet = optimizer.adamw_checkpoint([a,a,a,b,b,b],17)
                    let saved = optimizer.adamw_restore(packet)
                    result = tensor.scalar(saved[0]) + tensor.scalar(tensor.sum(saved[1])) + tensor.scalar(saved[6])
                }
            }
        """)
        self.assertIsNone(error)
        self.assertEqual(results["Answer"], 24)

    def test_adamw_rejects_malformed_checkpoints(self):
        for expr in ("optimizer.adamw_checkpoint([a,a],1)",
                     "optimizer.adamw_checkpoint([a,a,b],1)",
                     "optimizer.adamw_restore(a)"):
            with self.subTest(expr=expr):
                _, error = self.assert_parity("""
                    module M {
                        calculation Answer {
                            let a = tensor.ones([1],"f64")
                            let b = tensor.full([1],-1.0,"f64")
                            result = EXPR
                        }
                    }
                """.replace("EXPR", expr))
                self.assertEqual(error, "OPT-006")

    def test_conv_adamw_preserves_initial_weights_and_applies_decay(self):
        results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let x = tensor.zeros([1,1,2,2], "f32")
                    let w = tensor.ones([1,1,1,1], "f32")
                    let trained = optimizer.train_conv_adamw(x,x,w,2,0.5,0.9,0.999,0.00001,0.5)
                    result = tensor.scalar(tensor.subtract(trained,w))
                }
            }
            """
        )
        self.assertIsNone(error)
        self.assertEqual(results["Answer"], -0.4375)

    def test_full_batch_training_does_not_change_initial_weights(self):
        results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let x = tensor.ones([2, 1], "f32")
                    let y = tensor.ones([2, 1], "f32")
                    let w = tensor.zeros([1, 1], "f32")
                    let learned = optimizer.train_mse_sgd(x, y, w, 2, 0.25)
                    result = tensor.scalar(tensor.subtract(learned, w))
                }
            }
            """
        )
        self.assertIsNone(error)
        self.assertEqual(results["Answer"], 0.75)

    def test_auto_microbatch_size_handles_short_tail(self):
        from unittest.mock import patch
        with patch.dict("os.environ", REASONSCRIPT_MICROBATCH_BYTES="30000"):
            results, error = self.assert_parity(
                """
                module M {
                    calculation Answer -> int {
                        let x = tensor.zeros([130, 16], "f32")
                        let y = tensor.zeros([130, 8], "f32")
                        let w = tensor.zeros([16, 8], "f32")
                        result = optimizer.microbatch_size(x, y, w)
                    }
                }
                """
            )
        self.assertIsNone(error)
        self.assertEqual(results["Answer"], 32)

    def test_weighted_microbatch_accumulation(self):
        results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let total = tensor.zeros([2], "f32")
                    let a = tensor.create([3.0, 5.0], "f32")
                    let b = tensor.create([-1.0, 1.0], "f32")
                    let partial = optimizer.accumulate(total, a, 0.75)
                    let combined = optimizer.accumulate(partial, b, 0.25)
                    result = tensor.to_array(combined)
                }
            }
            """
        )
        self.assertIsNone(error)
        self.assertEqual(results["Answer"], [2.0, 4.0])

    def test_sgd_step_matches_closed_form(self):
        results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let w = tensor.create([1.0, 2.0], "f64")
                    let g = tensor.create([0.1, 0.2], "f64")
                    let updated = optimizer.sgd(w, g, 0.5)
                    result = tensor.to_array(updated)
                }
            }
            """
        )
        self.assertIsNone(error)
        self.assertEqual(results["Answer"], [0.95, 1.9])

    def test_momentum_velocity_and_step_match_closed_form(self):
        results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let w = tensor.create([1.0], "f64")
                    let g = tensor.create([0.1], "f64")
                    let velocity = tensor.create([0.05], "f64")
                    let new_velocity = optimizer.momentum_velocity(g, velocity, 0.9)
                    let updated = optimizer.momentum(w, g, velocity, 0.5, 0.9)
                    result = tensor.to_array(new_velocity)
                }
            }
            """
        )
        self.assertIsNone(error)
        # new_velocity = 0.9*0.05 + 0.1 = 0.145
        self.assertAlmostEqual(results["Answer"][0], 0.145, places=12)

    def test_momentum_param_uses_updated_velocity(self):
        results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let w = tensor.create([1.0], "f64")
                    let g = tensor.create([0.1], "f64")
                    let velocity = tensor.create([0.05], "f64")
                    let updated = optimizer.momentum(w, g, velocity, 0.5, 0.9)
                    result = tensor.to_array(updated)
                }
            }
            """
        )
        self.assertIsNone(error)
        # new_velocity = 0.145; w' = 1.0 - 0.5*0.145 = 0.9275
        self.assertAlmostEqual(results["Answer"][0], 0.9275, places=12)

    def test_adam_moment_updates_match_closed_form(self):
        results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let g = tensor.create([0.1], "f64")
                    let m = tensor.create([0.02], "f64")
                    let v = tensor.create([0.0005], "f64")
                    let new_m = optimizer.adam_moment1(g, m, 0.9)
                    let new_v = optimizer.adam_moment2(g, v, 0.999)
                    result = tensor.to_array(new_v)
                }
            }
            """
        )
        self.assertIsNone(error)
        expected_v = 0.999 * 0.0005 + 0.001 * (0.1**2)
        self.assertAlmostEqual(results["Answer"][0], expected_v, places=12)

    def test_adam_first_step_matches_closed_form(self):
        results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let w = tensor.create([1.0], "f64")
                    let g = tensor.create([0.1], "f64")
                    let m = tensor.create([0.0], "f64")
                    let v = tensor.create([0.0], "f64")
                    let updated = optimizer.adam(w, g, m, v, 1, 0.001, 0.9, 0.999, 0.00000001)
                    result = tensor.to_array(updated)
                }
            }
            """
        )
        self.assertIsNone(error)
        beta1, beta2, eps, lr = 0.9, 0.999, 1e-8, 0.001
        new_m = 0.1 * 0.1
        new_v = 0.001 * (0.1**2)
        m_hat = new_m / (1 - beta1**1)
        v_hat = new_v / (1 - beta2**1)
        expected = 1.0 - lr * (m_hat / (math.sqrt(v_hat) + eps))
        self.assertAlmostEqual(results["Answer"][0], expected, places=12)

    def test_adamw_applies_decoupled_weight_decay_on_top_of_adam(self):
        adam_results, _ = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let w = tensor.create([1.0], "f64")
                    let g = tensor.create([0.1], "f64")
                    let m = tensor.create([0.0], "f64")
                    let v = tensor.create([0.0], "f64")
                    let updated = optimizer.adam(w, g, m, v, 1, 0.001, 0.9, 0.999, 0.00000001)
                    result = tensor.to_array(updated)
                }
            }
            """
        )
        adamw_results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let w = tensor.create([1.0], "f64")
                    let g = tensor.create([0.1], "f64")
                    let m = tensor.create([0.0], "f64")
                    let v = tensor.create([0.0], "f64")
                    let updated = optimizer.adamw(w, g, m, v, 1, 0.001, 0.9, 0.999, 0.00000001, 0.01)
                    result = tensor.to_array(updated)
                }
            }
            """
        )
        self.assertIsNone(error)
        # adamw = adam - lr*weight_decay*param = adam_result - 0.001*0.01*1.0
        self.assertAlmostEqual(adamw_results["Answer"][0], adam_results["Answer"][0] - 0.001 * 0.01 * 1.0, places=12)

    def test_multi_step_adam_loop_converges_towards_target(self):
        # A real (small) training loop: minimize (w - 2.0)^2 via its
        # analytic gradient 2*(w - 2.0), driving w towards 2.0 over 30
        # Adam steps -- exercises the step-count/bias-correction path
        # across many iterations, not just a single call. Kept short
        # (30 iterations, lr=0.5) to stay under TensorPolicy's
        # max_live_tensors (each iteration allocates several fresh,
        # never-collected refs; this loop never calls
        # `runtime.collect()`, matching how the rest of this test module
        # exercises the interpreter directly rather than through a real
        # `reason run` session, which collects between calculations).
        source = """
        module M {
            calculation Answer {
                let w = tensor.create([0.0], "f64")
                let m = tensor.create([0.0], "f64")
                let v = tensor.create([0.0], "f64")
                let step = 0
                while step < 30 {
                    let diff = tensor.subtract(w, tensor.create([2.0], "f64"))
                    let g = tensor.multiply(diff, tensor.create([2.0], "f64"))
                    step = step + 1
                    m = optimizer.adam_moment1(g, m, 0.9)
                    v = optimizer.adam_moment2(g, v, 0.999)
                    w = optimizer.adam(w, g, m, v, step, 0.5, 0.9, 0.999, 0.00000001)
                }
                result = tensor.to_array(w)
            }
        }
        """
        # A plain `assertEqual` bit-for-bit comparison (what `assert_parity`
        # does for every single-call test above) is too strict here: even
        # with matching pow implementations (Rust uses `powf`, matching
        # Python's float `**`), 30 iterations of elementwise ops compound
        # ULP-level libm differences between platforms into a real (if
        # tiny) last-digit divergence -- not a correctness bug, just two
        # valid floating-point evaluation paths. Every individual
        # optimizer *op* is still proven bit-exact by the single-call
        # tests elsewhere in this file.
        ir = self.prepare_ir(source)
        python_results, python_error = python_outcome(ir)
        self.assertIsNone(python_error)
        self.assertAlmostEqual(python_results["Answer"][0], 2.0, delta=0.1)
        if _BINARY is not None:
            rust_results, rust_error = rust_outcome(ir)
            self.assertIsNone(rust_error)
            self.assertAlmostEqual(rust_results["Answer"][0], python_results["Answer"][0], places=9)


class OptimizerErrorParityTests(SourceParityMixin, unittest.TestCase):
    def test_step_zero_is_rejected(self):
        _results, error = self.assert_parity(
            """
            module M {
                calculation Answer {
                    let w = tensor.create([1.0], "f64")
                    let g = tensor.create([0.1], "f64")
                    let m = tensor.create([0.0], "f64")
                    let v = tensor.create([0.0], "f64")
                    let updated = optimizer.adam(w, g, m, v, 0, 0.001, 0.9, 0.999, 0.00000001)
                    result = tensor.to_array(updated)
                }
            }
            """
        )
        self.assertEqual(error, "OPT-005")

    @unittest.skipUnless(_BINARY is not None, "reason-computation-runtime binary not built")
    def test_hand_built_short_argument_ir_reports_opt_002_without_panicking(self):
        # `frontend/tensor/optimizers.py`'s static validation guarantees
        # exact argument counts for anything lowered from real .rsn
        # source, so this can only be reached via hand-built IR -- but
        # `optimizer_dispatch.rs`'s internal helpers index `args`
        # positionally (including a few raw `args[N]` clones for
        # momentum/adam/adamw's shared sub-computations), so a short
        # argument list must still be rejected gracefully rather than
        # panicking (an index-out-of-range slice panic, not a normal
        # RuntimeError, if the dispatcher didn't check the count upfront).
        ir = {
            "schema": "reason-computation-ir/0.1",
            "package": None,
            "calculations": ["Answer"],
            "functions": [
                {
                    "id": "Answer",
                    "parameters": [],
                    "entry_block": "b0",
                    "blocks": [
                        {
                            "id": "b0",
                            "instructions": [],
                            "terminator": {
                                "kind": "result",
                                "value": {
                                    "op": "call_optimizer",
                                    "function_id": "optimizer.momentum",
                                    "arguments": [{"op": "const", "kind": "int", "value": 1}],
                                },
                            },
                        }
                    ],
                }
            ],
        }
        outcome = run_ir(ir, binary=_BINARY)
        self.assertFalse(outcome.ok)
        self.assertEqual(outcome.error_code, "OPT-002")

    def test_non_tensor_argument_is_rejected_statically(self):
        with self.assertRaises(SurfaceSyntaxError) as raised:
            parse(
                """
                module M {
                    calculation Answer {
                        result = optimizer.sgd(1.0, 2.0, 0.5)
                    }
                }
                """
            )
        self.assertIn("OPT-003", str(raised.exception))

    def test_wrong_argument_count_is_rejected_statically(self):
        with self.assertRaises(SurfaceSyntaxError) as raised:
            parse(
                """
                module M {
                    calculation Answer {
                        let w = tensor.create([1.0], "f64")
                        let g = tensor.create([0.1], "f64")
                        result = tensor.to_array(optimizer.sgd(w, g))
                    }
                }
                """
            )
        self.assertIn("OPT-002", str(raised.exception))

    def test_unknown_optimizer_function_is_rejected_statically(self):
        with self.assertRaises(SurfaceSyntaxError) as raised:
            parse(
                """
                module M {
                    calculation Answer {
                        let w = tensor.create([1.0], "f64")
                        result = tensor.to_array(optimizer.rmsprop(w))
                    }
                }
                """
            )
        self.assertIn("OPT-001", str(raised.exception))


class OptimizerAstEvaluatorTests(unittest.TestCase):
    """The (older) AST-walking evaluator gets its own optimizer.* dispatch
    branch too (`integrated_computation_runtime._expression`), used
    whenever Phase 6's Rust-first path falls back to Python (e.g.
    `--trace`). Confirms that branch actually works, independent of the
    computation_ir/Rust pipeline exercised everywhere else in this file.
    """

    def test_ast_evaluator_executes_sgd_step(self):
        program = parse(
            """
            module M {
                calculation Answer {
                    let w = tensor.create([1.0, 2.0], "f64")
                    let g = tensor.create([0.1, 0.2], "f64")
                    let updated = optimizer.sgd(w, g, 0.5)
                    result = tensor.to_array(updated)
                }
            }
            """
        )
        result = execute_program(program).to_dict()
        self.assertEqual(result["result"], [0.95, 1.9])


class OptimizerTensorManifestIndependenceTests(unittest.TestCase):
    """`optimizer.*` must stay fully outside the Tensor Standard Functions
    registry: it is not part of the `tensor_function_manifest.json`
    stability contract (see `frontend/tensor/optimizers.py`'s docstring
    and `TensorRuntime.call_optimizer`'s)."""

    def test_optimizer_functions_are_not_in_tensor_contracts(self):
        from frontend.tensor.runtime import TensorRuntime

        runtime = TensorRuntime()
        for name in (
            "optimizer.sgd",
            "optimizer.momentum",
            "optimizer.adam",
            "optimizer.adamw",
        ):
            self.assertNotIn(name, runtime.contracts)


if __name__ == "__main__":
    unittest.main()
