struct Params {
    m: u32,
    k: u32,
    n: u32,
    multiply: u32, // Reduction axis mask for reduce_*
    slot: u32,
    second_mul: u32, // Reduction input scale bits
    square: u32, // Reduction output scale bits
    rank: u32,
    dims: array<vec4<u32>, 3>,
}
@group(0) @binding(0) var<storage, read> a: array<f32>;
@group(0) @binding(1) var<storage, read> b: array<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<uniform> p: Params;

// Preserve eager TSF-010 diagnostics even for unused intermediate results.
@group(0) @binding(4) var<storage, read_write> invalid: array<atomic<u32>>;

fn write_result(i: u32, value: f32) {
    out[i] = value;
    if (bitcast<u32>(value) & 0x7f800000u) == 0x7f800000u {
        atomicMin(&invalid[p.slot], i);
    }
}

fn input_a(i:u32, packed_input:bool)->f32 {
    if packed_input {return unpack2x16float(bitcast<u32>(a[i/2u]))[i%2u];}
    return a[i];
}
fn input_b(i:u32, packed_input:bool)->f32 {
    if packed_input {return unpack2x16float(bitcast<u32>(b[i/2u]))[i%2u];}
    return b[i];
}

@compute @workgroup_size(256)
fn elementwise(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i < p.n {
        let av=input_a(i,(p.rank & 1u)!=0u);
        let bv=input_b(i,(p.rank & 2u)!=0u);
        switch p.multiply {
            case 1u: { write_result(i,av*bv); }
            case 2u: { write_result(i,av-bv); }
            case 3u: { write_result(i,select(0.0,av,bv>0.0)); }
            case 5u: { write_result(i,log(av)); }
            case 6u: { write_result(i,-av); }
            case 8u: { write_result(i,av*bitcast<f32>(p.second_mul)); }
            case 7u: { write_result(i,av/bv); }
            case 4u: { write_result(i,av-bitcast<f32>(p.second_mul)*bv); }
            default: { write_result(i,av+bv); }
        }
    }
}

var<workgroup> lhs: array<Product, 256>;
var<workgroup> rhs: array<Product, 256>;

fn tiled_dot(id: vec3<u32>, local: vec3<u32>) -> f32 {
    let slot = local.y * 16u + local.x;
    var sum = 0.0;
    for (var base = 0u; base < p.k; base += 16u) {
        lhs[slot] = 0.0;
        rhs[slot] = 0.0;
        if id.y < p.m && base + local.x < p.k {
            lhs[slot] = product_a(select(id.y * p.k + base + local.x, (base + local.x) * p.m + id.y, p.multiply == 1u));
        }
        if id.x < p.n && base + local.y < p.k {
            rhs[slot] = product_b(select((base + local.y) * p.n + id.x, id.x * p.k + base + local.y, p.multiply == 2u));
        }
        workgroupBarrier();
        for (var i = 0u; i < 16u; i++) {
            sum += widen(lhs[local.y * 16u + i] * rhs[i * 16u + local.x]);
        }
        workgroupBarrier();
    }
    return sum;
}

@compute @workgroup_size(16, 16)
fn matmul(@builtin(global_invocation_id) id: vec3<u32>,
          @builtin(local_invocation_id) local: vec3<u32>) {
    let sum = tiled_dot(id, local);
    if id.x < p.n && id.y < p.m {
        write_result(id.y * p.n + id.x, sum);
    }
}

// Keep the first output for other consumers and for the gradient tape.
// The second operation consumes the register value without loading it again.
@group(0) @binding(5) var<storage, read> other: array<f32>;
@group(0) @binding(6) var<storage, read_write> second: array<f32>;

@compute @workgroup_size(256)
fn fused(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i < p.n {
        let v = select(a[i] + b[i], a[i] * b[i], p.multiply != 0u);
        write_result(i, v);
        let w = select(other[i], v, p.square != 0u);
        let result = select(v + w, v * w, p.second_mul != 0u);
        second[i] = result;
        if (bitcast<u32>(result) & 0x7f800000u) == 0x7f800000u {
            atomicMin(&invalid[p.slot + 1u], i);
        }
    }
}

// m = output groups, k = reduction width, n = tiles per group.
// For non-contiguous axes the mask in multiply separates the two coordinates.
fn input_offset(group: u32, item: u32) -> u32 {
    if p.rank == 0u { return group * p.k + item; }
    var g = group;
    var j = item;
    var offset = 0u;
    var stride = 1u;
    for (var d = p.rank; d > 0u; d--) {
        let axis = d - 1u;
        let width = p.dims[axis / 4u][axis % 4u];
        if (p.multiply & (1u << axis)) != 0u {
            offset += (j % width) * stride;
            j /= width;
        } else {
            offset += (g % width) * stride;
            g /= width;
        }
        stride *= width;
    }
    return offset;
}

var<workgroup> partial: array<f32, 256>;

@compute @workgroup_size(256)
fn reduce_tile(@builtin(workgroup_id) wg: vec3<u32>,
               @builtin(local_invocation_index) lane: u32) {
    let tile = wg.x + wg.y * 65535u;
    if tile >= p.m * p.n { return; }
    let item = (tile % p.n) * 256u + lane;
    var v = 0.0;
    if item < p.k {
        v = a[input_offset(tile / p.n, item)] * bitcast<f32>(p.second_mul);
    }
    partial[lane] = v;
    workgroupBarrier();
    for (var step = 128u; step > 0u; step >>= 1u) {
        if lane < step {
            partial[lane] += partial[lane + step];
        }
        workgroupBarrier();
    }
    if lane == 0u {
        // Intermediate overflows propagate into the final output, whose
        // index (not a partial tile number) belongs in diagnostics.
        if p.n == 1u {
            write_result(tile, partial[0] * bitcast<f32>(p.square));
        } else {
            out[tile] = partial[0];
        }
    }
}

// Short reductions use one thread per output rather than a mostly idle tile.
@compute @workgroup_size(256)
fn reduce_short(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= p.m { return; }
    var total = 0.0;
    for (var j = 0u; j < p.k; j++) {
        total += a[input_offset(id.x, j)] * bitcast<f32>(p.second_mul);
    }
    write_result(id.x, total * bitcast<f32>(p.square));
}

@compute @workgroup_size(256)
fn relu(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < p.n { write_result(id.x, max(0.0, a[id.x])); }
}

// dims[0].xy contains the row and column strides of the broadcast bias.
fn bias_offset(row: u32, col: u32) -> u32 {
    return row * p.dims[0].x + col * p.dims[0].y;
}

@compute @workgroup_size(256)
fn bias_add(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < p.m * p.n {
        write_result(id.x, a[id.x] + b[bias_offset(id.x / p.n, id.x % p.n)]);
    }
}

@compute @workgroup_size(16, 16)
fn linear(@builtin(global_invocation_id) id: vec3<u32>,
          @builtin(local_invocation_id) local: vec3<u32>) {
    let sum = tiled_dot(id, local);
    if id.x < p.n && id.y < p.m {
        write_result(id.y * p.n + id.x, sum + other[bias_offset(id.y, id.x)]);
    }
}

@compute @workgroup_size(16, 16)
fn linear_relu(@builtin(global_invocation_id) id: vec3<u32>,
               @builtin(local_invocation_id) local: vec3<u32>) {
    let sum = tiled_dot(id, local);
    if id.x < p.n && id.y < p.m {
        let i = id.y * p.n + id.x;
        let z = sum + other[bias_offset(id.y, id.x)];
        write_result(i, z);
        second[i] = max(0.0, z);
    }
}

// Explicit matmul -> add -> relu has two observable intermediate values.
@group(0) @binding(7) var<storage, read_write> activation: array<f32>;

@compute @workgroup_size(16, 16)
fn matmul_bias_relu(@builtin(global_invocation_id) id: vec3<u32>,
                    @builtin(local_invocation_id) local: vec3<u32>) {
    let sum = tiled_dot(id, local);
    if id.x < p.n && id.y < p.m {
        let i = id.y * p.n + id.x;
        write_result(i, sum);
        let z = sum + other[bias_offset(id.y, id.x)];
        second[i] = z;
        if (bitcast<u32>(z) & 0x7f800000u) == 0x7f800000u {
            atomicMin(&invalid[p.slot + 1u], i);
        }
        activation[i] = max(0.0, z);
    }
}

// One workgroup per axis slice. k is the axis length, n the inner stride.
@compute @workgroup_size(256)
fn softmax(@builtin(workgroup_id) wg: vec3<u32>,
           @builtin(local_invocation_index) lane: u32) {
    let group = wg.x + wg.y * 65535u;
    if group >= p.m { return; }
    let base = (group / p.n) * p.n * p.k + group % p.n;
    var peak = a[base];
    for (var j = lane; j < p.k; j += 256u) {
        peak = max(peak, a[base + j * p.n]);
    }
    partial[lane] = peak;
    workgroupBarrier();
    for (var step = 128u; step > 0u; step >>= 1u) {
        if lane < step { partial[lane] = max(partial[lane], partial[lane + step]); }
        workgroupBarrier();
    }
    peak = partial[0];
    workgroupBarrier();
    var total = 0.0;
    for (var j = lane; j < p.k; j += 256u) {
        total += exp(a[base + j * p.n] - peak);
    }
    partial[lane] = total;
    workgroupBarrier();
    for (var step = 128u; step > 0u; step >>= 1u) {
        if lane < step { partial[lane] += partial[lane + step]; }
        workgroupBarrier();
    }
    let denominator = partial[0];
    for (var j = lane; j < p.k; j += 256u) {
        let i = base + j * p.n;
        write_result(i, exp(a[i] - peak) / denominator);
    }
}

// Spatial layout: m = output elements, k/n = input/output channels.
// dims contains (IH,IW,OH,OW), (KH,KW,SH,SW), (PH,PW,DH,DW).
fn convolution(i: u32) -> f32 {
    let hw = p.dims[0];
    let window = p.dims[1];
    let pad = p.dims[2];
    let plane = i / (hw.z * hw.w);
    let channel = plane % p.n;
    let batch = plane / p.n;
    let local_channels = p.k / p.multiply;
    let group = channel / (p.n / p.multiply);
    let origin = vec2<u32>((i / hw.w) % hw.z, i % hw.w) * window.zw;
    var value = 0.0;
    if p.second_mul != 0u { value = other[channel]; }
    for (var c = 0u; c < local_channels; c++) {
        let input_base = (batch * p.k + group * local_channels + c) * hw.x * hw.y;
        let weight_base = (channel * local_channels + c) * window.x * window.y;
        for (var y = 0u; y < window.x; y++) {
            let iy = origin.x + y * pad.z;
            if iy < pad.x || iy - pad.x >= hw.x { continue; }
            for (var x = 0u; x < window.y; x++) {
                let ix = origin.y + x * pad.w;
                if ix >= pad.y && ix - pad.y < hw.y {
                    let input_index = input_base + (iy - pad.x) * hw.y + (ix - pad.y);
                    value += widen(product_a(input_index) * product_b(weight_base + y * window.y + x));
                }
            }
        }
    }
    return value;
}

@compute @workgroup_size(256)
fn conv2d(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < p.m { write_result(id.x, convolution(id.x)); }
}

@compute @workgroup_size(256)
fn conv2d_relu(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < p.m {
        let z = convolution(id.x);
        write_result(id.x, z);
        second[id.x] = max(0.0, z);
    }
}

fn pool_value(i:u32)->f32 {
    let hw = p.dims[0];
    let window = p.dims[1];
    let pad = p.dims[2].xy;
    let plane = i / (hw.z * hw.w);
    let origin = vec2<u32>((i / hw.w) % hw.z, i % hw.w) * window.zw;
    let start = max(origin, pad) - pad;
    let end = min(max(origin + window.xy, pad) - pad, hw.xy);
    let maximum = p.square != 0u;
    var value = select(0.0, bitcast<f32>(0xff7fffffu), maximum);
    for (var y = start.x; y < end.x; y++) {
        for (var x = start.y; x < end.y; x++) {
            let v = input_a((plane * hw.x + y) * hw.y + x,p.multiply!=0u);
            value = select(value + v * bitcast<f32>(p.second_mul), max(value, v), maximum);
        }
    }
    if !maximum {
        let valid = end - min(start, end);
        let count = select(valid.x * valid.y, window.x * window.y, p.rank != 0u);
        value *= 1.0 / (bitcast<f32>(p.second_mul) * f32(count));
    }
    return value;
}

@compute @workgroup_size(256)
fn pool2d(@builtin(global_invocation_id) id:vec3<u32>){
    if id.x<p.m {write_result(id.x,pool_value(id.x));}
}

fn store_pair(i:u32, pair:vec2<f32>) {
    if !(abs(pair.x)<=65504.0) {atomicMin(&invalid[p.slot],i);}
    if !(abs(pair.y)<=65504.0) {atomicMin(&invalid[p.slot],min(i+1u,p.m-1u));}
    out[i/2u]=bitcast<f32>(pack2x16float(pair));
}

@compute @workgroup_size(256)
fn pool_half(@builtin(global_invocation_id) id:vec3<u32>){
    let i=id.x*2u;
    if i<p.m {store_pair(i,vec2<f32>(pool_value(i),pool_value(min(i+1u,p.m-1u))));}
}

// Treat the two exchanged dimensions, the span between them and the
// contiguous suffix as a single flattened block. Outer indices stay fixed.
@compute @workgroup_size(256)
fn swap_axes(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= p.m { return; }
    let dims = p.dims[0]; // A, middle, B, suffix
    let j = i / dims.w;
    let ax = j % dims.x;
    let middle = (j / dims.x) % dims.y;
    let bx = (j / dims.x / dims.y) % dims.z;
    let outer = j / dims.x / dims.y / dims.z;
    let src = ((outer * dims.x + ax) * dims.y + middle) * dims.z + bx;
    write_result(i, a[src * dims.w + i % dims.w]);
}

// Each workgroup shares one 18x18 input patch (including the halo)
// across a 16x16 output tile and four filters. No im2col allocation.
var<workgroup> patch_data: array<Product,324>;
fn conv_tile(wg:vec3<u32>, local:vec3<u32>, lane:u32) -> vec4<f32> {
    let hw=p.dims[0];
    let cols=(hw.w+15u)/16u;
    let origin=vec2<u32>(wg.x%cols,wg.x/cols)*16u;
    let plane=wg.y*4u;
    let channel=plane%p.n;
    let batch=plane/p.n;
    var z=vec4<f32>(0.0);
    if p.second_mul!=0u {
        z=vec4<f32>(other[channel],other[channel+1u],other[channel+2u],other[channel+3u]);
    }
    for(var c=0u;c<p.k;c++){
        for(var j=lane;j<324u;j+=256u){
            let xy=origin+vec2<u32>(j%18u,j/18u)-p.dims[2].yx;
            var v=Product(0.0);
            if xy.x<hw.y && xy.y<hw.x {
                v=product_a(((batch*p.k+c)*hw.x+xy.y)*hw.y+xy.x);
            }
            patch_data[j]=v;
        }
        workgroupBarrier();
        let stride=p.k*9u;
        for(var i=0u;i<9u;i++){
            let src=patch_data[(local.y+i/3u)*18u+local.x+i%3u];
            let idx=channel*stride+c*9u+i;
            let products=src*vec4<Product>(product_b(idx),product_b(idx+stride),product_b(idx+2u*stride),product_b(idx+3u*stride));
            z+=vec4<f32>(widen(products.x),widen(products.y),widen(products.z),widen(products.w));
        }
        workgroupBarrier();
    }
    return z;
}

@compute @workgroup_size(16,16)
fn tiled_conv(@builtin(workgroup_id) wg:vec3<u32>,@builtin(local_invocation_id) local:vec3<u32>,@builtin(local_invocation_index) lane:u32) {
    let z=conv_tile(wg,local,lane);
    let hw=p.dims[0];
    let cols=(hw.w+15u)/16u;
    let pos=vec2<u32>(wg.x%cols,wg.x/cols)*16u+local.xy;
    if pos.x<hw.w && pos.y<hw.z {
        for(var k=0u;k<4u;k++){
            let idx=((wg.y*4u+k)*hw.z+pos.y)*hw.w+pos.x;
            write_result(idx,z[k]);

        }
    }
}

@compute @workgroup_size(16,16)
fn tiled_conv_relu(@builtin(workgroup_id) wg:vec3<u32>,@builtin(local_invocation_id) local:vec3<u32>,@builtin(local_invocation_index) lane:u32) {
    let z=conv_tile(wg,local,lane);
    let hw=p.dims[0];
    let cols=(hw.w+15u)/16u;
    let pos=vec2<u32>(wg.x%cols,wg.x/cols)*16u+local.xy;
    if pos.x<hw.w && pos.y<hw.z {
        for(var k=0u;k<4u;k++){
            let idx=((wg.y*4u+k)*hw.z+pos.y)*hw.w+pos.x;
            write_result(idx,z[k]);
            second[idx]=max(0.0,z[k]);
        }
    }
}

// a = upstream gradient, b = saved forward tensor. Gather contributions
// by destination so overlapping windows never race on an f32 write.
@compute @workgroup_size(256)
fn conv_dx(@builtin(global_invocation_id) id:vec3<u32>){
    let hw=p.dims[0];
    var i=id.x;
    if p.square!=0u {
        // Interleave eight input channels, four adjacent pixels per lane
        // group. Retain the scalar reduction order for every dX element.
        let area=hw.x*hw.y;
        let block=id.x/(8u*area);
        let offset=id.x%(8u*area);
        i=(block*8u+(offset/4u)%8u)*area+offset/32u*4u+offset%4u;
    }
    let win=p.dims[1];
    let pad=p.dims[2];
    let plane=i/(hw.x*hw.y);
    let batch=plane/p.k;
    if batch>=p.m/(p.n*hw.z*hw.w){return;}
    let ic=plane%p.k;
    let kc=p.k/p.multiply;
    let nc=p.n/p.multiply;
    let pos=vec2<u32>((i/hw.y)%hw.x,i%hw.y)+pad.xy;
    var total=0.0;
    // Unit stride and dilation: clip the 3x3 footprint once per input.
    // Keep the same output-channel and filter accumulation order.
    if p.multiply==1u && all(win==vec4<u32>(3u,3u,1u,1u)) && all(pad.zw==vec2<u32>(1u)){
        let lo=pos+1u-min(pos+1u,hw.zw);
        let hi=min(pos+1u,vec2<u32>(3u));
        for(var oc=0u;oc<p.n;oc++){
            let src=(batch*p.n+oc)*hw.z*hw.w;
            let filter_base=(oc*p.k+ic)*9u;
            for(var y=lo.x;y<hi.x;y++){
                let row=src+(pos.x-y)*hw.w+pos.y;
                for(var x=lo.y;x<hi.y;x++){
                    total+=widen(product_a(row-x)*product_b(filter_base+y*3u+x));
                }
            }
        }
        write_result(i,total);
        return;
    }
    for(var j=0u;j<nc;j++){
        let oc=(ic/kc)*nc+j;
        for(var y=0u;y<win.x;y++){
            let dy=pos.x-y*pad.z;
            if dy%win.z!=0u || dy/win.z>=hw.z || pos.x<y*pad.z {continue;}
            for(var x=0u;x<win.y;x++){
                let dx=pos.y-x*pad.w;
                if dx%win.w==0u && dx/win.w<hw.w && pos.y>=x*pad.w {
                    total+=widen(product_a(((batch*p.n+oc)*hw.z+dy/win.z)*hw.w+dx/win.w)*
                           product_b(((oc*kc+ic%kc)*win.x+y)*win.y+x));
                }
            }
        }
    }
    write_result(i,total);
}

// One parallel reduction per OIHW weight, including batch and spatial axes.
fn weight_sum(i:u32,lane:u32)->f32 {
    let hw=p.dims[0];
    let win=p.dims[1];
    let pad=p.dims[2];
    let kc=p.k/p.multiply;
    let kernel_index=i/(win.x*win.y);
    let oc=kernel_index/kc;

    let ic=(oc/(p.n/p.multiply))*kc+kernel_index%kc;
    let offset=vec2<u32>((i/win.y)%win.x,i%win.y)*pad.zw;
    var total=0.0;
    // Factor a flattened position once. Keep the lane partition and
    // reduction order stable when reading packed FP16 activations.
    let area=hw.z*hw.w;
    for(var j=lane;j<p.m/p.n;j+=256u){
        let batch=j/area;
        let spatial=j-batch*area;
        let y=spatial/hw.w;
        let pos=vec2<u32>(y,spatial-y*hw.w)*win.zw+offset-pad.xy;
        if pos.x<hw.x && pos.y<hw.y {
            total+=widen(product_a((batch*p.n+oc)*area+spatial)*
                   product_b(((batch*p.k+ic)*hw.x+pos.x)*hw.y+pos.y));
        }
    }
    partial[lane]=total;
    workgroupBarrier();
    for(var step=128u;step>0u;step>>=1u){
        if lane<step {partial[lane]+=partial[lane+step];}
        workgroupBarrier();
    }
    return partial[0];
}
// Four adjacent filters reuse the same input. Keep scalar lane order.
var<workgroup> partial4:array<vec4<f32>,256>;
fn weight_sum4(i:u32,lane:u32)->vec4<f32> {
    let hw=p.dims[0];
    let win=p.dims[1];
    let pad=p.dims[2];
    let kc=p.k/p.multiply;
    let kernel_index=i/(win.x*win.y);
    let oc=kernel_index/kc;

    let ic=(oc/(p.n/p.multiply))*kc+kernel_index%kc;
    let offset=vec2<u32>((i/win.y)%win.x,i%win.y)*pad.zw;
    var total=vec4<f32>(0.0);
    // Factor a flattened position once. Keep the lane partition and
    // reduction order stable when reading packed FP16 activations.
    let area=hw.z*hw.w;
    for(var j=lane;j<p.m/p.n;j+=256u){
        let batch=j/area;
        let spatial=j-batch*area;
        let y=spatial/hw.w;
        let pos=vec2<u32>(y,spatial-y*hw.w)*win.zw+offset-pad.xy;
        if pos.x<hw.x && pos.y<hw.y {
            let j0=(batch*p.n+oc)*area+spatial;
            let x=product_b(((batch*p.k+ic)*hw.x+pos.x)*hw.y+pos.y);
            let g=vec4<Product>(product_a(j0),product_a(j0+area),product_a(j0+2u*area),product_a(j0+3u*area))*x;
            total+=vec4<f32>(widen(g.x),widen(g.y),widen(g.z),widen(g.w));
        }
    }
    partial4[lane]=total;
    workgroupBarrier();
    for(var step=128u;step>0u;step>>=1u){
        if lane<step {partial4[lane]+=partial4[lane+step];}
        workgroupBarrier();
    }
    return partial4[0];
}
@compute @workgroup_size(256)
fn conv_dw4(@builtin(workgroup_id) wg:vec3<u32>,@builtin(local_invocation_index) lane:u32){
    let block=wg.x+wg.y*65535u;
    let stride=p.k*p.dims[1].x*p.dims[1].y;
    let i=(block/stride)*4u*stride+block%stride;
    if i>=stride*p.n{return;}
    let g=weight_sum4(i,lane);
    if lane==0u {
        for(var k=0u;k<4u;k++){write_result(i+k*stride,g[k]);}
    }
}
fn weight_valid(i:u32)->bool {
    return i<p.n*(p.k/p.multiply)*p.dims[1].x*p.dims[1].y;
}
@compute @workgroup_size(256)
fn conv_dw(@builtin(workgroup_id) wg:vec3<u32>,@builtin(local_invocation_index) lane:u32){
    let i=wg.x+wg.y*65535u;
    if !weight_valid(i){return;}
    let gradient=weight_sum(i,lane);
    if lane==0u {write_result(i,gradient);}
}

@group(0) @binding(11) var<uniform> adam:Params;
@group(0) @binding(12) var<storage,read> master:array<f32>;

// One group owns an OIHW element and both of its moment outputs.
// Keep the old weights available for the independent input gradient.
@compute @workgroup_size(256)
fn fused_dw(@builtin(workgroup_id) wg:vec3<u32>,@builtin(local_invocation_index) lane:u32){
    let i=wg.x+wg.y*65535u;
    if !weight_valid(i){return;}
    let raw=weight_sum(i,lane);
    // Preserve the old FP32 unscale rounding boundary before the Adam products.
    if lane==0u {
        if (bitcast<u32>(raw)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[p.slot],i);}
        partial[1]=raw*select(1.0,1.0/bitcast<f32>(scaling[0]),adam.n!=0u);
    }
    workgroupBarrier();
    if lane!=0u {return;}
    let g=partial[1];
    let hyper=bitcast<vec4<f32>>(adam.dims[0]);
    let corr=bitcast<vec4<f32>>(adam.dims[1]);
    let m=hyper.y*other[i]+bitcast<f32>(adam.dims[2].x)*g;
    // Match the two independent rounding paths of update and moment2 on
    // Metal. Reusing the update denominator for the stored state drifts.
    let v=fma(hyper.z,variance[i],bitcast<f32>(adam.dims[2].y)*(g*g));
    let delta=(m/corr.x)/(sqrt(v/corr.y)+hyper.w);
    second[i]=m;
    activation[i]=fma(bitcast<f32>(adam.dims[2].y),g*g,hyper.z*variance[i]);
    let w=master[i];
    write_result(i,w-hyper.x*delta-hyper.x*(corr.z*w));
    if (bitcast<u32>(v)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[adam.slot],i);}
}

@compute @workgroup_size(256)
fn pool_dx(@builtin(global_invocation_id) id:vec3<u32>){
    let i=id.x;
    let hw=p.dims[0];
    let win=p.dims[1];
    let pad=p.dims[2].xy;
    let plane=i/(hw.x*hw.y);
    if plane>=p.m/(hw.z*hw.w){return;}
    let pos=vec2<u32>((i/hw.y)%hw.x,i%hw.y)+pad;
    let lo=(pos-min(pos,win.xy-1u)+win.zw-1u)/win.zw;
    let hi=min(pos/win.zw+1u,hw.zw);
    var total=0.0;
    for(var y=lo.x;y<hi.x;y++){
        for(var x=lo.y;x<hi.y;x++){
            let origin=vec2<u32>(y,x)*win.zw;
            let start=max(origin,pad)-pad;
            let end=min(origin+win.xy-pad,hw.xy);
            let grad=a[(plane*hw.z+y)*hw.w+x];
            if p.square!=0u {
                // CPU max_by chooses the last equal maximum.
                var best=i;
                for(var r=start.x;r<end.x;r++){
                    for(var s=start.y;s<end.y;s++){
                        let idx=(plane*hw.x+r)*hw.y+s;
                        if b[idx]>=b[best] {best=idx;}
                    }
                }
                if best==i {total+=grad;}
            } else {
                let size=select(end-start,win.xy,p.rank!=0u);
                total+=grad/f32(size.x*size.y);
            }
        }
    }
    write_result(i,total);
}

@compute @workgroup_size(256)
fn expand_grad(@builtin(global_invocation_id) id:vec3<u32>){
    if id.x>=p.m {return;}
    var src=0u;
    var stride=1u;
    var j=id.x;
    for(var k=p.rank;k>0u;k--){
        let axis=k-1u;
        let dim=p.dims[axis/4u][axis%4u];
        if (p.multiply & (1u<<axis))==0u {
            src+=(j%dim)*stride;
            stride*=dim;
        }
        j/=dim;
    }
    write_result(id.x,a[src]*bitcast<f32>(p.second_mul));
}

@compute @workgroup_size(256)
fn softmax_grad(@builtin(workgroup_id) wg:vec3<u32>,@builtin(local_invocation_index) lane:u32){
    let row=wg.x+65535u*wg.y;
    if row>=p.m {return;}
    let base=(row/p.n)*p.n*p.k+row%p.n;
    var total=0.0;
    for(var j=lane;j<p.k;j+=256u){
        let i=base+j*p.n;
        total+=select(a[i]*b[i],a[i],p.rank!=0u);
    }
    partial[lane]=total;
    workgroupBarrier();
    for(var step=128u;step>0u;step>>=1u){
        if lane<step {partial[lane]+=partial[lane+step];}
        workgroupBarrier();
    }
    for(var j=lane;j<p.k;j+=256u){
        let i=base+j*p.n;
        write_result(i,select(b[i]*(a[i]-partial[0]),a[i]-b[i]*partial[0],p.rank!=0u));
    }
}

// Optimizer state remains FP32. The state-only calls and parameter calls
// both consume the previous state, matching the functional CPU API.
@group(0) @binding(8) var<storage,read> variance:array<f32>;
@compute @workgroup_size(256)
fn optimizer(@builtin(global_invocation_id) id:vec3<u32>){
    let i=id.x;
    if i>=p.m {return;}
    let hyper=bitcast<vec4<f32>>(p.dims[0]); // lr, beta1, beta2, epsilon
    let corr=bitcast<vec4<f32>>(p.dims[1]); // 1-beta1^t, 1-beta2^t, decay
    let beta=hyper.y;
    switch p.multiply {
        case 0u: { write_result(i, beta*b[i]+a[i]); }
        case 1u: { write_result(i, beta*b[i]+bitcast<f32>(p.dims[2].x)*a[i]); }
        case 2u: { write_result(i, beta*b[i]+bitcast<f32>(p.dims[2].x)*(a[i]*a[i])); }
        case 3u: { write_result(i, a[i]-hyper.x*(beta*other[i]+b[i])); }
        default: {
            let grad=b[i];
            let m=beta*other[i]+bitcast<f32>(p.dims[2].x)*grad;
            let v=hyper.z*variance[i]+bitcast<f32>(p.dims[2].y)*(grad*grad);
            let delta=(m/corr.x)/(sqrt(v/corr.y)+hyper.w);
            write_result(i,a[i]-hyper.x*delta-hyper.x*(corr.z*a[i]));
        }
    }
}

@compute @workgroup_size(256)
fn pack_half(@builtin(global_invocation_id) id:vec3<u32>){
    let i=id.x*2u;
    if i>=p.m {return;}
    let x=vec2<f32>(a[i],a[min(i+1u,p.m-1u)]);
    let bits=pack2x16float(x);
    if any(abs(x)>vec2<f32>(65504.0)) {atomicMin(&invalid[p.slot],i);}
    out[id.x]=bitcast<f32>(bits);
}

fn product_a(i:u32)->Product{
    if (p.rank & 1u)!=0u {return Product(unpack2x16float(bitcast<u32>(a[i/2u]))[i%2u]);}
    return Product(a[i]);
}
fn product_b(i:u32)->Product{
    if (p.rank & 2u)!=0u {return Product(unpack2x16float(bitcast<u32>(b[i/2u]))[i%2u]);}
    return Product(b[i]);
}

fn reduce_sum(value:f32,lane:u32)->f32{
    partial[lane]=value;
    workgroupBarrier();
    for(var step=128u;step>0u;step>>=1u){
        if lane<step {partial[lane]+=partial[lane+step];}
        workgroupBarrier();
    }
    return partial[0];
}

// First tile of mean((a-b)^2). Keep both saved tensors and the diagnostic
// slot for each operation. Larger means finish in the usual reduction tree.
@compute @workgroup_size(256)
fn mse(@builtin(global_invocation_id) id:vec3<u32>,@builtin(local_invocation_index) lane:u32){
    let i=id.x;
    var square=0.0;
    if i<p.m {
        let e=a[i]-b[i];
        write_result(i,e);
        square=e*e;
        second[i]=square;
        if (bitcast<u32>(square)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[p.slot+1u],i);}
    }
    let total=reduce_sum(square*bitcast<f32>(p.second_mul),lane);
    if lane==0u {activation[i/256u]=total*bitcast<f32>(p.square);}
}

@group(0) @binding(9) var<storage,read_write> row_sum:array<f32>;
// Last-axis softmax, log, label product and row sum in one workgroup.
@compute @workgroup_size(256)
fn cross_entropy(@builtin(workgroup_id) wg:vec3<u32>,@builtin(local_invocation_index) lane:u32){
    let row=wg.x+65535u*wg.y;
    if row>=p.m {return;}
    let base=row*p.k;
    var peak=a[base];
    for(var j=lane;j<p.k;j+=256u){peak=max(peak,a[base+j]);}
    partial[lane]=peak;
    workgroupBarrier();
    for(var step=128u;step>0u;step>>=1u){
        if lane<step {partial[lane]=max(partial[lane],partial[lane+step]);}
        workgroupBarrier();
    }
    peak=partial[0];
    workgroupBarrier();
    var total=0.0;
    for(var j=lane;j<p.k;j+=256u){total+=exp(a[base+j]-peak);}
    let denom=reduce_sum(total,lane);
    workgroupBarrier();
    var weighted=0.0;
    for(var j=lane;j<p.k;j+=256u){
        let i=base+j;
        let shifted=a[i]-peak;
        let log_prob=shifted-log(denom);
        write_result(i,exp(shifted)/denom);
        second[i]=log_prob;
        let v=log_prob*b[i];
        activation[i]=v;
        if (bitcast<u32>(log_prob)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[p.slot+1u],i);}
        if (bitcast<u32>(v)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[p.slot+2u],i);}
        weighted+=v;
    }
    let sum=reduce_sum(weighted,lane);
    if lane==0u {
        row_sum[row]=sum;
        if (bitcast<u32>(sum)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[p.slot+3u],row);}
    }
}

// Mini-batches select whole rows from a persistent dataset. VM validation
// guarantees that all integer indices are exactly representable in f32.
@compute @workgroup_size(256)
fn gather_rows(@builtin(global_invocation_id) id:vec3<u32>){
    let i=id.x;
    if i>=p.m {return;}
    var row=i32(i/p.k+p.second_mul);
    if p.multiply==0u {row=i32(b[i/p.k]);}
    let source=u32(select(row,row+i32(p.n),row<0));
    let j=source*p.k+i%p.k;
    if p.rank==1u {write_result(i,unpack2x16float(bitcast<u32>(a[j/2u]))[j%2u]);}
    else {write_result(i,a[j]);}
}

// Four adjacent columns and four rows per invocation. Reuse both operands
// in registers and keep each dot product in increasing K order.
fn outer_row(x: Product, y: vec4<Product>) -> vec4<f32> {
    let v = x * y;
    return vec4<f32>(widen(v.x), widen(v.y), widen(v.z), widen(v.w));
}

fn store_row(i: u32, v: vec4<f32>) {
    write_result(i, v.x);
    write_result(i + 1u, v.y);
    write_result(i + 2u, v.z);
    write_result(i + 3u, v.w);
}

@compute @workgroup_size(8, 8)
fn matmul4(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = id.x * 4u;
    let y = id.y * 4u;
    if x >= p.n || y >= p.m { return; }
    var r0 = vec4<f32>(0.0);
    var r1 = vec4<f32>(0.0);
    var r2 = vec4<f32>(0.0);
    var r3 = vec4<f32>(0.0);
    let sa = select(p.k, 1u, p.multiply == 1u);
    let sb = select(1u, p.k, p.multiply == 2u);
    for (var k = 0u; k < p.k; k++) {
        let j = select(k * p.n + x, x * p.k + k, p.multiply == 2u);
        let row = vec4<Product>(vec4<f32>(b[j], b[j+sb], b[j+2u*sb], b[j+3u*sb]));
        let i = select(y * p.k + k, k * p.m + y, p.multiply == 1u);
        r0 += outer_row(Product(a[i]), row);
        r1 += outer_row(Product(a[i + sa]), row);
        r2 += outer_row(Product(a[i + 2u*sa]), row);
        r3 += outer_row(Product(a[i + 3u*sa]), row);
    }
    let dst = y * p.n + x;
    store_row(dst, r0);
    store_row(dst + p.n, r1);
    store_row(dst + 2u*p.n, r2);
    store_row(dst + 3u*p.n, r3);
}

// Queue-ordered state. Status snapshots belong to individual submissions,
// so later batches cannot overwrite the decision for an earlier step.
@group(0) @binding(10) var<storage,read_write> scaling: array<u32>;
@compute @workgroup_size(256)
fn apply_scale(@builtin(global_invocation_id) id:vec3<u32>) {
    if id.x < p.n {
        let s = bitcast<f32>(scaling[0]);
        write_result(id.x, a[id.x] * select(s,1.0/s,p.multiply!=0u));
    }
}

@compute @workgroup_size(1)
fn decide_scale() {
    var s = bitcast<f32>(scaling[0]);
    var stable = scaling[1];
    var first = 0u;
    while first < p.m && atomicLoad(&invalid[first]) == 0xffffffffu {first++;}
    var action = 0u;
    if first >= p.n && first < p.k && s > 0.00390625 {
        stable=0u;
        s*=0.5;
        action=1u;
    } else if first==p.m && s<32768.0 {
        stable++;
        if stable==32u {stable=0u; s*=2.0; action=2u;}
    }
    scaling[0]=bitcast<u32>(s);
    scaling[1]=stable;
    atomicStore(&invalid[p.m],scaling[0]);
    atomicStore(&invalid[p.m+1u],stable);
    atomicStore(&invalid[p.m+2u],action);
}

@compute @workgroup_size(256)
fn relu_half(@builtin(global_invocation_id) id:vec3<u32>){
    let j=id.x*2u;
    if j>=p.m {return;}
    let pair=max(vec2<f32>(0.0),vec2<f32>(a[j],a[min(j+1u,p.m-1u)]));
    store_pair(j,pair);
}

@compute @workgroup_size(256)
fn widen_half(@builtin(global_invocation_id) id:vec3<u32>){
    let j=id.x;
    if j<p.m {out[j]=unpack2x16float(bitcast<u32>(a[j/2u]))[j%2u];}
}

// Each output column is an independent least-squares problem. No grid
// barrier is needed. Keep the weights and a chunk of residuals on chip.
var<workgroup> residual: array<f32, 256>;
@compute @workgroup_size(256)
fn train_mse_sgd(@builtin(workgroup_id) group:vec3<u32>, @builtin(local_invocation_index) lane:u32) {
    let col=group.x;
    let idx=lane*p.n+col;
    if lane<p.k {partial[lane]=other[idx];}
    workgroupBarrier();
    for(var step=0u;step<p.multiply;step++){
        var grad=0.0;
        for(var base=0u;base<p.m;base+=256u){
            let row=base+lane;
            if row<p.m {
                var pred=0.0;
                for(var j=0u;j<p.k;j++){pred+=a[row*p.k+j]*partial[j];}
                residual[lane]=pred-b[row*p.n+col];
            }
            workgroupBarrier();
            if lane<p.k {
                for(var j=0u;j<min(256u,p.m-base);j++){
                    grad+=a[(base+j)*p.k+lane]*residual[j];
                }
            }
            workgroupBarrier();
        }
        if lane<p.k {
            partial[lane]-=bitcast<f32>(p.second_mul)*(grad*(2.0/f32(p.m*p.n)));
            if (bitcast<u32>(partial[lane]) & 0x7f800000u)==0x7f800000u {
                atomicMin(&invalid[0],idx);
            }
        }
        workgroupBarrier();
    }
    if lane<p.k {write_result(idx,partial[lane]);}
}

// The derivative of mean((relu(z)-target)^2), including normalization.
@compute @workgroup_size(256)
fn cnn_delta(@builtin(global_invocation_id) id:vec3<u32>) {
    let i=id.x;
    if i<p.m {
        let target_value=input_b(i,p.rank!=0u);
        let scale=select(1.0,bitcast<f32>(scaling[0]),p.multiply!=0u);
        let grad=select(0.0,(a[i]-target_value)*(2.0/f32(p.m)),a[i]>0.0)*scale;
        if p.multiply!=0u && abs(grad)>65504.0 {atomicMin(&invalid[p.slot],i);}
        write_result(i,grad);
    }
}

// Each invocation owns a weight and its two moments throughout the graph.
@compute @workgroup_size(256)
fn cnn_adamw(@builtin(global_invocation_id) id:vec3<u32>) {
    let i=id.x;
    if i>=p.m {return;}
    let hyper=bitcast<vec4<f32>>(p.dims[0]);
    let corr=bitcast<vec4<f32>>(p.dims[1]);
    // Failed attempts and the entire speculative suffix leave weights
    // and moments untouched. Status slots remain sticky until resubmission.
    if atomicLoad(&invalid[1])!=0xffffffffu || atomicLoad(&invalid[2])!=0xffffffffu {return;}
    let g=a[i]/select(1.0,bitcast<f32>(scaling[0]),p.k!=0u);
    let m=hyper.y*second[i]+bitcast<f32>(p.dims[2].x)*g;
    let v=hyper.z*activation[i]+bitcast<f32>(p.dims[2].y)*(g*g);
    if (bitcast<u32>(v)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[p.slot],i);}
    second[i]=m;
    activation[i]=v;
    let delta=(m/corr.x)/(sqrt(v/corr.y)+hyper.w);
    let w=out[i];
    write_result(i,w-hyper.x*delta-hyper.x*(corr.z*w));
}

@compute @workgroup_size(1)
fn cnn_decide() {
    if atomicLoad(&invalid[6])!=0xffffffffu {return;}
    var scale=bitcast<f32>(scaling[0]);
    var stable=scaling[1];
    if atomicLoad(&invalid[1])!=0xffffffffu || atomicLoad(&invalid[2])!=0xffffffffu {
        if scale>0.00390625 {
            scale*=0.5;
            stable=0u;
            atomicStore(&invalid[6],p.m);
        }
    } else if scale<32768.0 {
        stable++;
        if stable==32u {
            scale*=2.0;
            stable=0u;
            atomicAdd(&invalid[7],1u);
        }
    }
    scaling[0]=bitcast<u32>(scale);
    scaling[1]=stable;
    atomicStore(&invalid[4],scaling[0]);
    atomicStore(&invalid[5],stable);
}

// A counter sequence for data loading, separate from tensor.random_*.
// Each symmetric swap is a bijection on [0,n), even for odd dataset sizes.
fn sample_word(x:u32)->u32{
    var v=x;
    v=(v^(v>>16u))*0x7feb352du;
    v=(v^(v>>15u))*0x846ca68bu;
    return v^(v>>16u);
}
fn sample_unit(key:u32,counter:u32)->f32{
    return f32(sample_word(key+counter)>>8u)*(1.0/16777216.0);
}
@compute @workgroup_size(256)
fn sample_data(@builtin(global_invocation_id) id:vec3<u32>){
    let i=id.x;
    if i>=p.m{return;}
    let key=sample_word(p.k^sample_word(p.n+0x9e3779b9u));
    if p.multiply==0u {
        var x=i;
        for(var r=0u;r<24u;r++){
            let round_key=sample_word(key+r);
            let partner=(round_key%p.m+p.m-x)%p.m;
            if (sample_word(round_key^min(partner,x)^0x85ebca6bu)&1u)!=0u {x=partner;}
        }
        write_result(i,f32(x));
    } else if p.multiply==1u {
        write_result(i,sample_unit(key,i));
    } else if p.multiply==3u {
        let prob=bitcast<f32>(p.dims[0].z);
        write_result(i,select(0.0,1.0/(1.0-prob),sample_unit(key,i)>=prob));
    } else {
        let w=p.dims[0].x;
        let image=i/p.dims[0].y;
        let flip=sample_unit(key^0x27d4eb2du,image)<bitcast<f32>(p.dims[0].z);
        let j=select(i,(i/w)*w+w-1u-i%w,flip);
        if p.multiply==4u {
            let h=p.dims[1].x;
            let pad=p.dims[1].y;
            let span=2u*pad+1u;
            let x=j%w+sample_word((key^0x5bd1e995u)+image)%span-pad;
            let y=j/w%h+sample_word((key^0x85ebca6bu)+image)%span-pad;
            var value=0.0;
            if x<w && y<h {value=a[j/(h*w)*(h*w)+y*w+x];}
            write_result(i,(value-bitcast<f32>(p.dims[1].z))/bitcast<f32>(p.dims[1].w));
            return;
        }
        let noise=(2.0*sample_unit(key,i)-1.0)*bitcast<f32>(p.dims[0].w);
        write_result(i,a[j]+noise);
    }
}

var<workgroup> weighted: array<f32,256>;
// Scale the incoming scalar before weighting the labels. Keeping the
// row reduction supports soft labels whose sum is not exactly one.
@compute @workgroup_size(256)
fn cross_entropy_grad(@builtin(workgroup_id) wg:vec3<u32>,@builtin(local_invocation_index) lane:u32){
    let row=wg.x+65535u*wg.y;
    if row>=p.m {return;}
    let scale=-(other[0]*bitcast<f32>(p.second_mul));
    var value=0.0;
    let i=row*p.k+lane;
    if lane<p.k {value=a[i]*scale;}
    // Keep the FP32 rounding point of the separate label multiply.
    weighted[lane]=value;
    let sum=reduce_sum(value,lane);
    if lane<p.k {write_result(i,weighted[lane]-b[i]*sum);}
}

// One lane accumulates four neighbouring filters without changing the
// scalar tap order. This avoids an almost empty 16x16 tile on small maps.
fn four_products(x:Product,i:u32,step:u32)->vec4<f32>{
    let v=x*vec4<Product>(product_b(i),product_b(i+step),product_b(i+2u*step),product_b(i+3u*step));
    return vec4<f32>(widen(v.x),widen(v.y),widen(v.z),widen(v.w));
}
@compute @workgroup_size(256)
fn conv_four(@builtin(global_invocation_id) id:vec3<u32>){
    if id.x>=p.m/4u{return;}
    let hw=p.dims[0];
    let area=hw.z*hw.w;
    let plane=id.x/area*4u;
    let channel=plane%p.n;
    let start=vec2<u32>(id.x%area/hw.w,id.x%hw.w)*p.dims[1].zw;
    let pad=p.dims[2].xy;
    let lo=pad-min(pad,start);
    let hi=min(vec2<u32>(3u),hw.xy+pad-start);
    var value=vec4<f32>(0.0);
    if p.second_mul!=0u{value=vec4<f32>(other[channel],other[channel+1u],other[channel+2u],other[channel+3u]);}
    for(var c=0u;c<p.k;c++){
        let src=(plane/p.n*p.k+c)*hw.x*hw.y;
        let w=(channel*p.k+c)*9u;
        for(var y=lo.x;y<hi.x;y++){
            let row=src+(start.x+y-pad.x)*hw.y+start.y-pad.y;
            for(var x=lo.y;x<hi.y;x++){
                value+=four_products(product_a(row+x),w+y*3u+x,p.k*9u);
            }
        }
    }
    for(var k=0u;k<4u;k++){write_result((plane+k)*area+id.x%area,value[k]);}
}

@compute @workgroup_size(256)
fn gather_pair(@builtin(global_invocation_id) id:vec3<u32>){
    gather_both(id.x,0u,p.slot);
}
@compute @workgroup_size(256)
fn gather_window(@builtin(global_invocation_id) id:vec3<u32>){
    let i=id.x;
    if i<p.dims[0].w{
        let index=b[p.second_mul+i];
        activation[i]=index;
        if (bitcast<u32>(index)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[p.slot],i);}
    }
    gather_both(i,p.second_mul,p.slot+1u);
}
fn gather_both(i:u32,start:u32,slot:u32){
    if i<p.m{
        let r=i32(b[start+i/p.k]);
        let row=u32(select(r,r+i32(p.n),r<0));
        let x=input_a(row*p.k+i%p.k,p.rank!=0u);
        out[i]=x;
        if (bitcast<u32>(x)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[slot],i);}
    }
    let dim=p.dims[0];
    if i<dim.x{
        let r=i32(b[start+i/dim.y]);
        let row=u32(select(r,r+i32(p.n),r<0));
        let j=row*dim.y+i%dim.y;
        var v=0.0;
        if dim.z!=0u {v=unpack2x16float(bitcast<u32>(other[j/2u]))[j%2u];}
        else {v=other[j];}
        second[i]=v;
        if (bitcast<u32>(v)&0x7f800000u)==0x7f800000u {atomicMin(&invalid[slot+1u],i);}
    }
}

// One workgroup per channel. Recompute population statistics from the saved
// input for the adjoint so the tape need not retain normalized activations.
fn bn_index(j:u32,c:u32)->u32{return (j/p.n*p.k+c)*p.n+j%p.n;}
@compute @workgroup_size(256)
fn batch_norm(@builtin(workgroup_id) wg:vec3<u32>,@builtin(local_invocation_index) lane:u32){
    let c=wg.x;
    let n=p.m/p.k;
    if p.multiply==5u {
        for(var j=lane;j<n;j+=256u){
            let i=bn_index(j,c);
            write_result(i,a[i]*b[c]+other[c]);
        }
        return;
    }
    let count=f32(n);
    var s=0.0;
    for(var j=lane;j<n;j+=256u){s+=a[bn_index(j,c)]/count;}
    let mean=reduce_sum(s,lane);
    workgroupBarrier();
    var sq=0.0;
    for(var j=lane;j<n;j+=256u){
        let v=a[bn_index(j,c)]-mean;
        sq+=v*v/count;
    }
    let variance=reduce_sum(sq,lane);
    if p.multiply==4u {
        if lane==0u {
            let decay=bitcast<f32>(p.second_mul);
            write_result(c,mix(mean,b[c],decay));
            write_result(c+p.k,mix(variance,b[c+p.k],decay));
        }
        return;
    }
    let inv=inverseSqrt(variance+bitcast<f32>(p.second_mul));
    workgroupBarrier();
    if p.multiply==0u {
        for(var j=lane;j<n;j+=256u){
            let i=bn_index(j,c);
            write_result(i,b[c]*(a[i]-mean)*inv+other[c]);
        }
        return;
    }
    var db=0.0;
    var dg=0.0;
    for(var j=lane;j<n;j+=256u){
        let i=bn_index(j,c);
        db+=b[i];
        dg+=b[i]*(a[i]-mean)*inv;
    }
    let shift=reduce_sum(db,lane);
    workgroupBarrier();
    let scale=reduce_sum(dg,lane);
    if p.multiply==1u {
        for(var j=lane;j<n;j+=256u){
            let i=bn_index(j,c);
            let z=(a[i]-mean)*inv;
            write_result(i,other[c]*inv*(b[i]-(shift+z*scale)/count));
        }
    }else if lane==0u{write_result(c,select(shift,scale,p.multiply==2u));}
}
