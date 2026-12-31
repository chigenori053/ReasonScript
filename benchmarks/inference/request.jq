# Supply one JSON input, an explicit entry, and a locally built IR file.
if (["Choose", "Combine", "Nearest", "Lookup", "Upsert", "Plan", "Size", "Block", "Predict"] | index($entry)) == null then
  error("Unknown inference entry")
else
  ($entry == "Predict") as $files |
  {
    schema: "reasonscript-runtime-request/1.0",
    request_id: "inference",
    operation: "execute",
    program: $ir[0],
    context: {
      numeric_mode: "compat-reference",
      backend: "RuntimeReal",
      resource_root: ".",
      capabilities: {filesystem_read: ($files or $entry == "Size" or $entry == "Block"), filesystem_write: $files, network: false},
      trace: {enabled: false},
      limits: (if $entry == "Combine" or $entry == "Nearest" or $entry == "Upsert" then {max_loop_iterations: 200000} elif $entry == "Lookup" then {max_loop_iterations: 300000} else {} end)
    }
  } + (if $files then {} else {entry: $entry, inputs: .} end)
end
