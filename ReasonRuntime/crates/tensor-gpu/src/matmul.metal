#include <metal_stdlib>
#include <metal_simdgroup_matrix>
using namespace metal;

// One 32-lane group computes a 32x32 tile. All edge tiles and partial K
// slices go to the guarded WGSL path before this kernel is selected.
kernel void simd_matmul(device const Scalar *a [[buffer(0)]],
                        device const Scalar *b [[buffer(1)]],
                        device float *out [[buffer(2)]],
                        constant uint *p [[buffer(3)]],
                        device atomic_uint *invalid [[buffer(4)]],
                        device const float *bias [[buffer(5)]],
                        uint2 tile [[threadgroup_position_in_grid]],
                        uint lane [[thread_index_in_simdgroup]]) {
    const uint m=p[0], k=p[1], n=p[2], x=tile.x*32;
    const uint batch=p[6] ? (tile.y*32)/m : 0;
    const uint y=tile.y*32-batch*m;
    b+=batch*k*n;
    out+=batch*m*n;
    const bool ta=p[3]==1, tb=p[3]==2;
    simdgroup_float8x8 acc[4][4];
    for (uint r=0;r<4;r++)
        for (uint c=0;c<4;c++)
            acc[r][c]=make_filled_simdgroup_matrix<float,8,8>(0.0f);
    for (uint j=0;j<k;j+=8) {
        simdgroup_matrix<Scalar,8,8> left[4], right[4];
        for (uint t=0;t<4;t++) {
            uint row=y+t*8, col=x+t*8;
            simdgroup_load(left[t], a+(ta ? j*m+row : row*k+j), ta ? m:k, ulong2(0),ta);
            simdgroup_load(right[t], b+(tb ? col*k+j : j*n+col), tb ? k:n, ulong2(0),tb);
        }
        for (uint r=0;r<4;r++)
            for (uint c=0;c<4;c++)
                simdgroup_multiply_accumulate(acc[r][c],left[r],right[c],acc[r][c]);
    }
    bool bad=false;
    for (uint r=0;r<4;r++)
        for (uint c=0;c<4;c++) {
            for (uint i=0;i<2;i++)
                bad |= (as_type<uint>(acc[r][c].thread_elements()[i]) & 0x7f800000u)==0x7f800000u;
            simdgroup_store(acc[r][c], out+(y+r*8)*n+x+c*8, n);
    }
    if (!simd_any(bad) && p[5]==0) return;
    simdgroup_barrier(mem_flags::mem_device);
    for (uint row=y;row<y+32;row++) {
        uint i=row*n+x+lane;
        if (p[5]) out[i]+=bias[row];
        if ((as_type<uint>(out[i]) & 0x7f800000u)==0x7f800000u)
            atomic_fetch_min_explicit(invalid+p[4],batch*m*n+i,memory_order_relaxed);
    }
}
