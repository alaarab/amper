    // node 1 Parameter
    let sg1 = select(vec3<f32>(0.018, 0.12, 0.32), v.payload_a.rgb, v.payload_b.w < 0.0);
    // node 2 Parameter
    let sg2 = select(vec3<f32>(0.04, 0.86, 0.63), v.payload_b.rgb, v.payload_b.w < 0.0);
    // node 3 Noise
    let sg3 = graph_noise(vec3(v.uv, 0.0).xy);
    // node 4 Mix
    let sg4 = mix(sg1, sg2, sg3.x);
    // node 5 Fresnel
    let sg5 = vec3(pow(1.0 - saturate(dot(normalize(v.normal), normalize(frame.eye.xyz - v.world))), 5.0));
    // node 6 Add
    let sg6 = sg4 + sg5;
    // node 7 Pbr
    let stamp = project_decals(receiver, DecalPaint(sg6, n, saturate(vec3(0.5).x), vec3(0.0), ao, saturate(vec3(0.0).x)), true);
