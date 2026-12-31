cbuffer Params : register(b0) {
    float4 ax, ay, az;
    float4 tint;
    // x = alpha mode (0 OPAQUE, 1 MASK, 2 BLEND, 3 LEGACY_CUTOUT), y = cutoff, z = baseColorFactor alpha.
    float4 alphaParams;
    float showEdges;
};
struct Point {float4 pos:SV_POSITION; float3 local:TEXCOORD0; float2 uv:TEXCOORD1; float3 bary:TEXCOORD2;};
Point vs(float3 pos:POSITION, float2 uv:TEXCOORD0, uint hidden:HIDDEN, uint id:SV_VertexID) {
    Point o;
    float4 v=float4(pos,1);
    o.pos=float4(dot(v,ax),dot(v,ay),dot(v,az),1);
    o.local=pos; o.uv=uv;
    // A constant 1 keeps internal diagonals away from the zero contour.
    uint mask = hidden | (1u << (id % 3u));
    o.bary = float3(mask & 1u, (mask >> 1u) & 1u, (mask >> 2u) & 1u);
    return o;
}
struct LinePoint { float4 pos:SV_POSITION; };
LinePoint vs_line(float3 pos:POSITION) {
    LinePoint o;
    float4 v=float4(pos,1);
    o.pos=float4(dot(v,ax),dot(v,ay),dot(v,az),1);
    return o;
}
float4 ps_line(LinePoint p):SV_TARGET {
    return float4(1.0,0.72,0.1,1);
}
Texture2D tex;
SamplerState samp;
float4 ps(Point p):SV_TARGET {
    float3 color;
    if(tint.w>0.5) {
        float4 c=tex.Sample(samp,p.uv);
        float alpha = c.a * alphaParams.z;
        color = c.rgb*tint.rgb;
        // OPAQUE ignores alpha completely. MASK applies its material cutoff.
        // BLEND keeps the previous cutout preview at 0.18 (no composite target).
        // LEGACY_CUTOUT is the explicit OBJ/FBX policy at cutoff 0.18.
        if(alphaParams.x>0.5 && alphaParams.x<1.5) {
            clip(alpha-alphaParams.y);
        }
        if(alphaParams.x>1.5 && alphaParams.x<2.5) {
            clip(alpha-0.18);
        }
        if(alphaParams.x>2.5) {
            clip(alpha-alphaParams.y);
        }
    } else {
        // Untextured and gray geometry views never clip surfaces by alpha mode.
        float3 n=normalize(cross(ddx(p.local), ddy(p.local)));
        float tone=0.46+0.54*abs(dot(n,normalize(float3(0.35,0.84,0.52))));
        color = tint.rgb*tone;
    }
    if (showEdges > 0.5) {
        float3 dx = ddx(p.bary), dy = ddy(p.bary);
        float3 dist = p.bary / max(sqrt(dx*dx+dy*dy), 1e-7);
        float edge = 1 - smoothstep(0.12, 1.08, min(dist.x,min(dist.y,dist.z)));
        float ink = dot(color,float3(0.299,0.587,0.114)) < 0.23 ? 0.92 : 0.015;
        color = lerp(color, ink.xxx, edge*0.88);
    }
    return float4(color,1);
}
// Comparison passes for one model in a CommonFrame. Geometry coverage and
// depth never sample the texture or clip by alpha; base color uses the
// material/texture color without lighting or edges. Background semantics are
// defined by the renderer's per-pass clears, not by these shaders.
float4 ps_coverage(Point p):SV_TARGET {
    return float4(1,1,1,1);
}
float4 ps_depth(Point p):SV_TARGET {
    return float4(p.pos.z,0,0,0);
}
float4 ps_base(Point p):SV_TARGET {
    float3 color=tint.rgb;
    if(tint.w>0.5) {
        color = tex.Sample(samp,p.uv).rgb*tint.rgb;
    }
    return float4(color,1);
}
// Alpha-tested visibility for comparison: OPAQUE is always visible, MASK and
// LEGACY_CUTOUT pass only when effective alpha >= cutoff, BLEND is excluded
// here and reported separately as coverage in ps_alpha_blend. Empty pixels are
// cleared to black; passing fragments are white.
float4 ps_alpha_visible(Point p):SV_TARGET {
    if(alphaParams.x>1.5 && alphaParams.x<2.5) discard;
    float alpha=alphaParams.z;
    if(tint.w>0.5) {
        alpha *= tex.Sample(samp,p.uv).a;
    }
    alpha = saturate(alpha);
    if(alphaParams.x>0.5) {
        clip(alpha-alphaParams.y);
    }
    return float4(1,1,1,1);
}
// Diagnostic BLEND coverage: BLEND fragments with effective alpha > 0 only.
// This is geometric coverage, not true translucent visibility/compositing.
float4 ps_alpha_blend(Point p):SV_TARGET {
    if(alphaParams.x<1.5 || alphaParams.x>=2.5) discard;
    float alpha=alphaParams.z;
    if(tint.w>0.5) {
        alpha *= tex.Sample(samp,p.uv).a;
    }
    if(alpha<=0.0) discard;
    return float4(1,1,1,1);
}
