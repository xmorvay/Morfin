//! What a setting changes on screen and what it costs, from PengVIn.

#[derive(Clone, Copy, Debug)]
pub struct Impact {
    pub visual: &'static str,
    pub performance: &'static str,
}

pub fn lookup(key: &str) -> Option<Impact> {
    let (visual, performance) = match key {
        // Output and timing
        "display.fullscreen" | "display_mode" => (
            "Fills the screen or keeps the picture in a window.",
            "At the same resolution, switching modes usually has little effect on FPS.",
        ),
        "display.aspect_ratio" => (
            "Filters available resolutions and fits the picture to the selected shape.",
            "Fitting a different shape can cut the number of pixels the GPU draws.",
        ),
        "display.output" | "display.resolution" => (
            "Sets the final picture size, including menus, text and the HUD.",
            "More pixels usually cost GPU time and video memory, even with upscaling.",
        ),
        "display.monitor" => (
            "Chooses the screen for full-screen play and its default resolution.",
            "The screen's resolution and refresh rate affect GPU load and smoothness.",
        ),
        "display.window_system" => (
            "Auto uses Wayland except under gamescope, where HDR needs an X11 window.",
            "Wayland and X11 can differ in frame pacing and input lag.",
        ),
        "display.frame_interval" | "frame_rate" => (
            "Caps gameplay FPS for steadier motion while menus follow the screen refresh.",
            "A lower cap frees up the GPU but can make controls feel slower.",
        ),
        "display.vsync" | "sync_interval" => (
            "Keeps two frames from appearing on screen at once during camera pans.",
            "Waiting for the next refresh can delay input and limit FPS.",
        ),
        "display.frame_start" => (
            "Times each frame to show your latest input sooner.",
            "GPU Wait can lower FPS and needs frame latency set to 1.",
        ),
        "display.frame_warp" | "frame_warp" => (
            "Follows the latest mouse movement but can stretch the edges during fast turns.",
            "Uses extra GPU time to reduce the delay you feel when looking around.",
        ),
        "display.frame_latency" => (
            "Lets the GPU work on one or two frames at a time without changing detail.",
            "Two can raise FPS at the cost of an extra frame of input lag.",
        ),

        // Picture, camera and HUD
        "display.gamma" | "gamma" => (
            "Brightens or darkens midtones, with 15 as the neutral setting.",
            "Changing brightness this way has negligible impact on FPS.",
        ),
        "display.fov_third_person_foot" => (
            "Widen the view to see more around your character while walking.",
            "More scenery on screen can lower FPS on crowded streets.",
        ),
        "display.fov_third_person_vehicle" => (
            "A wider chase view shows more of the lanes beside your vehicle.",
            "Wider views can cost CPU and GPU time in traffic.",
        ),
        "display.fov_first_person_foot" | "first_person_fov" => (
            "A wider view shows more at the edges but makes distant targets look smaller.",
            "Showing more objects can add work for the CPU and GPU.",
        ),
        "display.fov_first_person_vehicle" => (
            "Widen the view from the driver's seat to see more of the cabin and side roads.",
            "A wider angle can lower FPS at busy junctions.",
        ),
        "display.hud_scale" => (
            "Enlarges or shrinks the HUD and minimap without zooming the scene.",
            "Resizing these elements has little effect on FPS.",
        ),
        "display.hud_placement" => (
            "Keeps the HUD near the centre on wide screens or moves it to the edges.",
            "Moving the HUD has no meaningful rendering cost.",
        ),
        "display.minimap_zoom" => (
            "Go below the default of 5 to see more streets or above it for a closer view.",
            "Changing the map view has little effect on FPS.",
        ),
        "display.hdr" | "hdr" => (
            "On an HDR display, bright lights stand out while shadows keep their detail.",
            "HDR output can use extra bandwidth, usually with little change in FPS.",
        ),
        "display.hdr_peak" | "hdr_peak_brightness" => (
            "Match peak brightness to the screen to keep detail in bright skies and lamps.",
            "The brightness limit has negligible effect on frame time.",
        ),
        "display.hdr_ui_white" | "hdr_paper_white" => (
            "Changes how bright text and HUD elements look against the HDR scene.",
            "This brightness adjustment has no meaningful FPS cost.",
        ),

        // Upscaling
        "display.upscaler" | "upscaler" => (
            "Rebuilds a full-size picture from fewer pixels but can soften moving detail.",
            "A lower render resolution often saves more GPU time than upscaling costs.",
        ),
        "display.upscaler_quality" | "upscaler_mode" => (
            "Higher presets start with more detail, so thin wires shimmer less in motion.",
            "Performance reduces GPU load, while Native AA draws at full resolution.",
        ),
        "display.render_scale" => (
            "Sets the starting resolution for built-in TAAU in place of its quality preset.",
            "A scale of 50% draws a quarter as many pixels, easing GPU load.",
        ),
        "display.fsr4_model" => (
            "Changes how FSR 4 recovers fine detail such as fences during a camera pan.",
            "On GPUs without fast FP8 support, try INT8 or Lite to raise FPS.",
        ),
        "display.fsr_sharpness" | "upscaler_sharpening" => (
            "Brings out texture after upscaling but can add bright outlines to dark edges.",
            "Adjusting the strength usually has little effect on FPS.",
        ),
        "display.dlss_preset" => (
            "Picks how DLSS handles moving edges unless Ray Reconstruction overrides it.",
            "Heavier models can cost rendered FPS even at the same resolution.",
        ),
        "display.ray_reconstruction" | "ray_reconstruction" => (
            "Uses DLSS to clean up speckles in ray-traced light and reflections.",
            "Full-resolution reflections can add substantial GPU work with ray tracing on.",
        ),
        "display.ray_regeneration" => (
            "On Radeon, reduces speckles in reflections, bounced light and distant shadows.",
            "Cleaning up more ray-traced effects can take extra GPU time.",
        ),
        "display.full_regeneration" => (
            "Keeps slightly finer detail in full-resolution reflections, such as in puddles.",
            "Cleaning up those reflections takes more than twice the GPU time.",
        ),
        "display.anti_aliasing" | "taa" => (
            "With upscaling off, TAA smooths jagged edges but can soften moving detail.",
            "Turning it off saves the GPU a pass over the picture.",
        ),

        // Neural rendering
        "display.neural_rendering" | "neural_rendering" => (
            "Adds fine detail to surfaces such as fabric and skin after upscaling.",
            "The extra GPU work can lower rendered FPS, especially at high resolutions.",
        ),
        "display.neural_model" => (
            "Changes how the model fills in details such as strands of hair and cloth.",
            "Silver Aardwold is larger than Small FP8 and may use more video memory.",
        ),
        "display.neural_style" => (
            "Changes colours and contrast, most visible in skin tones and shaded areas.",
            "The model still runs at every style, so expect little change in FPS.",
        ),
        "display.neural_style_grade" => (
            "Applies the style's colour palette as well as its texture treatment.",
            "The colour adjustment adds a small amount of GPU work.",
        ),
        "display.neural_grade_acceleration" => (
            "Aims to keep the same colours and contrast with a faster grading method.",
            "Can save GPU time when style grading is on.",
        ),
        "display.neural_intensity" => (
            "Blends in more or less of the enhanced image, including colour and texture.",
            "Turning the effect off saves more GPU time than lowering its strength.",
        ),
        "display.neural_local_tone" => (
            "Higher values make nearby highlights and shadows stand out from each other.",
            "Changing the contrast strength has little effect on frame time.",
        ),
        "display.neural_local_structure" => (
            "Adds definition to fine patterns such as stitching and cracks in pavement.",
            "Adjusting detail strength leaves most of the GPU work unchanged.",
        ),
        "display.neural_automatic_mask" => (
            "Finds areas of skin so faces can stay soft while clothing looks sharp.",
            "Detecting skin can add a little GPU work.",
        ),
        "display.neural_skin_linked" => (
            "Makes faces follow the same detail setting as the rest of the scene.",
            "Linking the controls has negligible impact on FPS.",
        ),
        "display.neural_skin_structure" => (
            "Higher values bring out pores and lines on faces when skin detail is unlinked.",
            "Adjusting skin detail alone has little effect on FPS.",
        ),
        "display.neural_seed_fixed" => (
            "Keeps grain from dancing between frames but can reveal a fixed pattern.",
            "Reusing the pattern has little effect on GPU time.",
        ),
        "display.neural_pre_history" => (
            "Combines recent frames to keep fine patterns from flickering during motion.",
            "Reading earlier images needs memory bandwidth and can cost GPU time.",
        ),
        "display.neural_history_f16" => (
            "Keeps past frames at lower precision, usually with little visible change.",
            "Uses less video memory and bandwidth while input history is on.",
        ),
        "display.neural_history_strength" => (
            "Blends in more of the past image to steady detail, risking trails behind cars.",
            "Changing the blend has little cost once input history is on.",
        ),

        // Frame generation
        "display.frame_generation" | "frame_generation" => (
            "Fills gaps between rendered frames for smoother motion, sometimes with trails.",
            "Can raise displayed FPS but lower rendered FPS and add input lag.",
        ),
        "display.frame_generation_frames" => (
            "2x adds one frame between rendered frames and 3x adds two.",
            "A higher multiplier can raise displayed FPS but also takes more GPU time.",
        ),
        "display.frame_generation_guard" => (
            "Pauses generation when rendered FPS stays low to avoid distorted motion.",
            "Saves GPU time below 30 rendered FPS and resumes generation above 40.",
        ),
        "display.xefg_async" => (
            "Overlaps XeFG with rendering without changing image detail.",
            "Can improve FPS when the GPU limits performance.",
        ),
        "display.frame_catch_up" => (
            "Shortens the wait of frames that are late and leaves the others alone.",
            "Off uses the earlier frame pacing.",
        ),
        "display.fsr_paced" => (
            "Spaces each extra FSR frame more evenly between the two rendered frames.",
            "Timing the frames can smooth out judder without raising rendered FPS.",
        ),
        "display.fsr_motion" => (
            "Reduces trails around lights and moving edges in SDR with FSR 2×.",
            "Adds GPU work and enables paced frame generation for smoother motion.",
        ),
        "display.fsr_graphics_present" => (
            "Changes how paced FSR shows frames and can make camera pans less even.",
            "Can prevent stalls and timeouts on GPUs that struggle with paced FSR.",
        ),
        "display.mfg_lean" => (
            "At 3x and above, favouring the nearest real frame cuts trails but may add judder.",
            "Changing how much the frames blend has little effect on FPS.",
        ),
        "display.mfg_decisive" => (
            "At 3x and above, higher values reduce double outlines on moving objects.",
            "Changing how edges blend has little effect on generation speed.",
        ),
        "display.refresh_slots" => (
            "Times generated frames to the screen refresh for steadier motion.",
            "Frames that would miss a refresh can be skipped, limiting displayed FPS.",
        ),

        // Ray tracing
        "display.load_ray_tracing" => (
            "Off removes ray-traced light, shadows and reflections until the next launch.",
            "Skipping ray data frees more video memory than switching to Minimal.",
        ),
        "display.ray_tracing" => (
            "Minimal keeps nearby reflections, while Custom lets you pick individual effects.",
            "Minimal cuts GPU work by skipping ray-traced lighting and shadows.",
        ),
        "display.ray_traced_reflections" => (
            "Shows objects outside the camera view in wet roads, windows and car paint.",
            "Wet streets can cost more GPU time when many surfaces reflect the scene.",
        ),
        "display.ray_traced_lighting" => (
            "Bounces colour from sunlit walls into shade, adding depth to covered areas.",
            "Turning this off can save substantial GPU time in built-up areas.",
        ),
        "display.ray_traced_shadows" => (
            "Follows the outlines of objects blocking sunlight and nearby lamps more closely.",
            "Turning this off helps most when many lights cast ray-traced shadows.",
        ),
        "display.sharp_sun_shadows" => (
            "Keeps leaves, railings and wires apart in the shadows they cast in sunlight.",
            "Traces the sun for every pixel, which takes GPU time in daylight.",
        ),
        "display.full_reflections" => (
            "Renders reflections at full detail so street signs look sharper in glass.",
            "Tracing more pixels can take substantial GPU time at high resolutions.",
        ),
        "display.radiance_cache" => (
            "Reuses light in shade and rough reflections, which can lag behind changes.",
            "Trades video memory for less repeated work on the GPU.",
        ),

        // Detail and effects
        "display.texture_detail" => (
            "Drops the finest texture layers at 50% or 25%, softening signs and roads.",
            "Lower settings use less video memory and can ease stutters when it runs low.",
        ),
        "display.tree_lod_distance" => (
            "Higher values keep detailed branches visible farther down the road.",
            "Longer distances cost more CPU and GPU time on tree-lined roads.",
        ),
        "display.small_objects" => (
            "Hides small props earlier, so street clutter may pop in as you approach.",
            "Skipping small objects can ease CPU and GPU load in busy scenes.",
        ),
        "display.vignette" | "vignette" => (
            "Darkens the corners and adds a colour gradient around the edge of the screen.",
            "The shading around the edges usually costs very little GPU time.",
        ),
        "display.depth_of_field" | "depth_of_field" => (
            "Blurs scenery outside the focus area to draw attention to the subject.",
            "Switching off the blur saves GPU time in shots that use it.",
        ),
        "display.heat_haze" | "heat_haze" => (
            "Makes distant scenery ripple when viewed through hot air.",
            "Disabling the distortion can save a little GPU time in hot scenes.",
        ),
        "display.colour_filter" => (
            "Neutralises the yellow-green cast so whites and greys look less warm.",
            "Changing the colour balance has little effect on FPS.",
        ),
        "display.advanced_graphics" => (
            "Reveals individual controls for lighting, textures and other effects.",
            "Showing or hiding these controls leaves rendering speed unchanged.",
        ),

        // Preset and lighting
        "graphics.preset" => (
            "Replaces individual graphics choices with a console's lighting and detail levels.",
            "Series S saves video memory, while PS5 Pro adds costly ray-traced shadows.",
        ),
        "graphics.ambient_lighting_quality" => (
            "Refines the shading under cars and in corners where little light reaches.",
            "Higher quality adds GPU work across the picture, especially at high resolution.",
        ),
        "graphics.lighting_quality" | "lighting_quality" => (
            "Refines how surfaces catch direct light from street lamps and headlights.",
            "Higher settings take more GPU time when many lights are in view.",
        ),
        "graphics.global_illumination_quality" | "global_illumination_quality" => (
            "With ray-traced lighting on, improves the colour and detail of light in shade.",
            "Higher quality can cost substantial GPU time indoors and on city streets.",
        ),
        "graphics.reflection_quality" | "reflection_quality" => (
            "Preserves finer reflected detail on wet streets, windows and polished cars.",
            "Higher quality takes more GPU time where shiny surfaces fill the view.",
        ),
        "graphics.mirror_quality" | "mirror_quality" => (
            "Makes small objects and faces in a mirror easier to make out.",
            "Drawing a more detailed second view costs GPU time when a mirror is visible.",
        ),
        "graphics.subsurface_scatter_quality" | "subsurface_scatter_quality" => (
            "Softens light passing through skin so faces look less waxy in close shots.",
            "Most of the extra GPU work shows up when faces fill the screen.",
        ),
        "graphics.alpha_transmission" | "alpha_transmission" => (
            "Keeps small panes of glass visible from farther away.",
            "Drawing more layers of glass can cost GPU time around shopfronts.",
        ),
        "graphics.scattering_volume_quality" => (
            "Refines the spread of sunlight through the sky, especially near the horizon.",
            "Finer sky lighting can take extra GPU time and video memory.",
        ),
        "graphics.volumetrics_lighting_quality" | "volumetrics_lighting_quality" => (
            "Brings out shafts of sunlight in haze and the glow of headlights in fog.",
            "Higher settings can take more GPU time in foggy scenes with many lights.",
        ),
        "graphics.volumetrics_raymarch_quality" => (
            "Refines the outlines and depth of cloud banks and patches of mist.",
            "Finer steps through fog and clouds can raise GPU load.",
        ),
        "graphics.volumetrics_raymarch_resolution_unclamped"
        | "volumetrics_raymarch_resolution_unclamped" => (
            "Removes the detail limit on fog and clouds so their edges can look sharper.",
            "The extra pixels can be expensive in GPU time and video memory at 4K.",
        ),
        "graphics.timecycle_quality" | "timecycle_quality" => (
            "May refine how the sky and outdoor lighting change at dawn and dusk.",
            "Higher settings may add GPU work as outdoor lighting changes.",
        ),

        // Shadows
        "graphics.sun_shadow_quality" | "directional_shadow_quality" => (
            "High keeps fine sun shadows farther away and Ultra gives them sharper edges.",
            "Raising this can cost GPU time and memory across large outdoor scenes.",
        ),
        "graphics.local_shadow_quality" | "local_shadow_quality" => (
            "Adds detail to shadows from nearby lamps and headlights.",
            "Higher settings take more GPU time at night where many lights overlap.",
        ),
        "graphics.directional_screen_space_shadow_quality"
        | "directional_screen_space_shadow_quality" => (
            "Adds small shadows where feet meet the road so people look grounded.",
            "Checking more of the screen costs GPU time, especially at high resolution.",
        ),
        "graphics.shadow_alpha_shadow_quality" | "shadow_alpha_shadow_quality" => (
            "Refines how light and shade fall through glass, smoke and other thin layers.",
            "Layered transparent surfaces can add GPU work when casting shadows.",
        ),
        "graphics.shadow_alpha_tinted_shadows" | "shadow_alpha_tinted_shadows" => (
            "Lets coloured glass cast a matching tint on the ground behind it.",
            "Adding colour costs a little GPU time where light passes through glass.",
        ),
        "graphics.shadow_grass_shadows" | "shadow_grass_shadows" => (
            "Gives individual clumps of grass more distinct shadows.",
            "Lowering this can improve FPS in dense fields and parks.",
        ),
        "graphics.shadow_long_shadows" | "shadow_long_shadows" => (
            "Keeps small objects casting shadows farther away in sunlight and moonlight.",
            "Covering more ground takes extra GPU time and video memory.",
        ),
        "graphics.shadow_particle_shadows" | "shadow_particle_shadows" => (
            "Lets smoke and spray darken surfaces as they pass over them.",
            "Dense smoke and explosions can add GPU work while they last.",
        ),
        "graphics.shadow_soft_shadows" | "shadow_soft_shadows" => (
            "Smooths stepped shadow edges for a softer transition from light to shade.",
            "More filtering can cost GPU time across large shadowed areas.",
        ),
        "graphics.terrain_shadow_quality" => (
            "Refines the outlines of shadows cast by hills, banks and ridges.",
            "More detailed terrain shadows can lower FPS in open country.",
        ),
        "graphics.world_height_shadow_quality" | "world_height_shadow_quality" => (
            "Adds broad shadows across the landscape where higher ground blocks light.",
            "Higher values can increase GPU time and memory use across wide views.",
        ),

        // Ray tracing quality
        "graphics.bvh_quality" | "bvh_quality" => (
            "Lets smaller or more distant objects show up in reflections and cast shadows.",
            "A larger scene uses more video memory and can slow ray tracing.",
        ),
        "graphics.rt_directional_shadows" | "rt_directional_shadows" => (
            "Traces sunlight around objects for more precise outdoor shadow edges.",
            "Low skips this ray-tracing pass to save GPU time in daylight.",
        ),
        "graphics.rt_local_shadows" | "rt_local_shadows" => (
            "Lets nearby lamps and headlights cast ray-traced shadows on passing objects.",
            "Low uses cheaper shadow maps, especially helpful in night traffic.",
        ),
        "graphics.rt_lod_light_shadows" | "rt_lod_light_shadows" => (
            "Lets distant lights cast shadows, adding depth to the city at night.",
            "Tracing more lights adds GPU work and can use extra video memory.",
        ),
        "graphics.rt_dynamic_shadows" | "rt_dynamic_shadows" => (
            "May help ray-traced shadows follow moving vehicles and characters.",
            "Updating shadows for moving objects may cost GPU time in traffic.",
        ),

        // Textures
        "graphics.texture_quality" | "texture_quality" => (
            "Keeps lettering on signs and patterns on walls crisp at close range.",
            "Higher quality uses more video memory and can cause stutter if it fills up.",
        ),
        "graphics.texture_streaming_quality" | "texture_streaming_quality" => (
            "Loads sharp textures farther ahead, reducing blur as you drive towards them.",
            "Preparing detail sooner uses more video memory and storage bandwidth.",
        ),
        "graphics.max_tex_upgrades_per_frame" | "max_tex_upgrades_per_frame" => (
            "Controls how many surfaces can sharpen in each frame as new scenery loads.",
            "Filling in detail sooner can cause brief hitches during streaming.",
        ),
        "graphics.manual_mip_bias" | "manual_mip_bias" => (
            "Negative values bring out fine texture but can make roads shimmer in motion.",
            "Sharper texture levels use more memory bandwidth on the GPU.",
        ),
        "graphics.vehicle_max_texture_quality" | "vehicle_max_texture_quality" => (
            "May keep paintwork, badges and lettering sharper on nearby vehicles.",
            "Higher limits can use more video memory in traffic.",
        ),
        "graphics.weapon_max_texture_quality" | "weapon_max_texture_quality" => (
            "May sharpen markings and surface wear on weapons viewed up close.",
            "Raising this limit can use more video memory when detailed weapons load.",
        ),
        "graphics.pom_quality" | "pom_quality" => (
            "Makes flat brickwork and paving look deeper when seen at an angle.",
            "The depth effect costs more GPU time when a textured wall fills the view.",
        ),
        "graphics.decal_quality" | "decal_quality" => (
            "Makes tyre marks, stains and bullet holes look clearer against surfaces.",
            "Higher detail can use extra GPU time and memory where many marks overlap.",
        ),
        "graphics.tessellation" | "tessellation" => (
            "Adds geometry so uneven ground and water have smoother contours.",
            "Extra triangles can slow the GPU near rough ground and open water.",
        ),

        // World
        "graphics.lod_scale" | "lod_scale" => (
            "Higher values keep scenery detailed farther away, reducing sudden changes.",
            "Drawing and loading more scenery puts extra load on the CPU and GPU.",
        ),
        "graphics.grass_lod" | "grass_lod" => (
            "Extends the distance at which individual blades and tufts stay visible.",
            "Longer distances can cost GPU time in fields and on grassy slopes.",
        ),
        "graphics.tree_quality" | "tree_quality" => (
            "Adds detail to trunks and foliage and keeps it visible farther away.",
            "Many detailed trees can slow the GPU in parks and forests.",
        ),
        "graphics.tree_tessellation_enabled" | "tree_tessellation_enabled" => (
            "Adds shape to tree trunks and branches for smoother outlines up close.",
            "Extra geometry needs more GPU work and can raise memory use.",
        ),
        "graphics.imposter_quality" | "imposter_quality" => (
            "Sharpens the flat images that stand in for distant trees and buildings.",
            "Higher detail uses more video memory, especially across wide views.",
        ),
        "graphics.terrain_quality" | "terrain_quality" => (
            "Adds shape to slopes, banks and uneven ground so outlines look less angular.",
            "Drawing more ground detail can cost GPU time in open areas.",
        ),
        "graphics.deepsurface_quality" | "deepsurface_quality" => (
            "Makes footprints and tyre ruts look more defined in sand or mud.",
            "Updating tracks costs more GPU time on ground that changes shape.",
        ),
        "graphics.vehicle_lod_bias" | "vehicle_lod_bias" => (
            "Changes how far away details such as wheels and bodywork come into view.",
            "Keeping detailed cars farther away costs CPU and GPU time in traffic.",
        ),
        "graphics.vehicle_hd_count" | "vehicle_hd_count" => (
            "A higher limit may keep more nearby cars at full detail at once.",
            "Busy traffic can use more GPU time and video memory.",
        ),
        "graphics.decoration_resolution_shift" | "decoration_resolution_shift" => (
            "Higher values may soften tattoos and other small surface designs.",
            "Lower-resolution designs can save a little video memory.",
        ),

        // Characters and effects
        "graphics.hair_quality" => (
            "Brings out individual strands and smooths hair outlines in close shots.",
            "Detailed hair can take extra GPU time when several faces are in view.",
        ),
        "graphics.hair_simulation_quality" | "hair_simulation_quality" => (
            "Makes hair move in more detail as characters run or turn their heads.",
            "Simulating more movement can lower FPS around groups of characters.",
        ),
        "graphics.hair_gpu_memory_budget" | "hair_gpu_memory_budget" => (
            "A larger budget may keep more hairstyles detailed in crowded scenes.",
            "Lowering this can free video memory for other effects.",
        ),
        "graphics.fur_display_quality" | "fur_display_quality" => (
            "Adds finer strands to animal coats and fur trim on clothing.",
            "Drawing fine strands costs more GPU time in close-ups.",
        ),
        "graphics.particle_quality" | "particle_quality" => (
            "Adds more detail to smoke, sparks and spray as they spread.",
            "Overlapping particles can cause brief FPS dips during explosions.",
        ),
        "graphics.particle_lighting_quality" | "particle_lighting_quality" => (
            "Refines the glow of flames through smoke and the way spray catches light.",
            "Lighting dense particles can cost GPU time in fires and heavy spray.",
        ),
        "graphics.damage_models_enabled" | "damage_models_enabled" => (
            "Shows the marks left by hits on characters and objects.",
            "Updating visible damage can add work during fights and collisions.",
        ),

        // Water
        "graphics.water_lighting_quality" | "water_lighting_quality" => (
            "Refines glints on waves and the way light reaches below the surface.",
            "Higher quality can cost GPU time when water fills much of the view.",
        ),
        "graphics.water_reflection_res_x" | "water_reflection_res_x" => (
            "More pixels across help separate thin reflected objects such as pier posts.",
            "Doubling the width doubles the pixels the GPU stores for each reflection.",
        ),
        "graphics.water_reflection_res_y" | "water_reflection_res_y" => (
            "More pixels vertically sharpen stacked details like reflected windows.",
            "Raising both height and width can quickly increase GPU and memory use.",
        ),
        "graphics.water_reflection_ssr" | "water_reflection_ssr" => (
            "Reflects nearby scenery on water but loses details as they leave the screen.",
            "Searching the picture for reflections adds GPU work near water.",
        ),
        "graphics.water_simulation_quality" | "water_simulation_quality" => (
            "Adds finer ripples and more detailed wakes behind boats and swimmers.",
            "Simulating more water movement can lower FPS around moving boats.",
        ),
        "graphics.water_surface_wave_sim_quality" | "water_surface_wave_sim_quality" => (
            "Refines rolling waves and smaller ripples across open water.",
            "Detailed waves can cost more GPU time at sea and along the coast.",
        ),
        "graphics.water_tessellation_quality" | "water_tessellation_quality" => (
            "Adds shape to the water surface so wave crests look less angular.",
            "Extra triangles can slow the GPU when looking across large waves.",
        ),

        // Image and performance
        "graphics.motion_blur" | "motion_blur" => (
            "Streaks fast movement to smooth camera turns at the expense of clarity.",
            "Disabling the blur can save GPU time, especially at high resolution.",
        ),
        "graphics.motion_blur_limit" | "motion_blur_limit" => (
            "May cap how far bright lights streak across the picture in a fast turn.",
            "Shorter streaks may reduce GPU work while motion blur is on.",
        ),
        "graphics.motion_blur_scale" | "motion_blur_scale" => (
            "Higher values smear moving scenery more during turns or fast driving.",
            "Changing strength usually saves less GPU time than disabling blur.",
        ),
        "graphics.sharpen_enabled" => (
            "Adds edge contrast on top of upscaler sharpening, which can create halos.",
            "The extra sharpening pass typically costs a little GPU time.",
        ),
        "graphics.ssro_sample_count" | "ssro_sample_count" => (
            "More samples may clean up edges where objects block reflections on screen.",
            "Taking more samples can cost GPU time on reflective surfaces.",
        ),
        "graphics.vrs_enabled" | "vrs_enabled" => (
            "Lets the title shade selected passes at coarser pixel rates.",
            "Can save a small amount of GPU work on devices with hardware VRS.",
        ),
        "graphics.transfer_queues_enabled" | "transfer_queues_enabled" => (
            "Lets the GPU copy new scenery while drawing, keeping detail the same.",
            "Loading and drawing together can reduce stutter on some GPUs.",
        ),

        // Overlays
        "display.perf_hud" => (
            "Press F3 to cycle from a simple FPS reading to detailed graphs and back.",
            "Gathering and drawing more readings uses a little extra CPU time.",
        ),
        "display.perf_hud_corner" => (
            "Moves the readings out of the way of the minimap or other HUD elements.",
            "Changing corners has no meaningful effect on FPS.",
        ),
        "display.perf_hud_scale" | "panel_scale" => (
            "Resizes the readings unless unpaced FSR frame generation fixes the panel size.",
            "A larger panel covers more pixels but usually costs little.",
        ),
        "display.perf_hud_alpha" => (
            "Fades the whole panel except with unpaced FSR frame generation.",
            "Lower opacity still draws the panel and saves little work.",
        ),
        "display.perf_hud_background" => (
            "Fades just the backdrop except with unpaced FSR frame generation.",
            "Changing just the backdrop has negligible effect on FPS.",
        ),
        "display.hud" => (
            "Adds a separate MangoHud panel for frame timing and hardware readings.",
            "Monitoring adds some work and switches FSR generation to paced delivery.",
        ),
        "display.hud_config" => (
            "Chooses which readings MangoHud shows and how the panel looks.",
            "Polling many sensors frequently can add CPU work.",
        ),
        "title.achievement_popups" => (
            "Shows a brief notice when you earn an achievement and keeps unlocks either way.",
            "The occasional notice has negligible effect on FPS.",
        ),

        // Hardware, camera and shaders
        "driver.gpu" => (
            "Chooses the graphics card and the effects and upscalers it can run.",
            "A faster card can raise FPS and more video memory can reduce stutter.",
        ),
        "title.console" | "display.console_profile" => (
            "Sets the default graphics when no preset is chosen, with less detail on Series S.",
            "Series S also reduces memory needs on cards with limited video memory.",
        ),
        "title.first_person" | "first_person" => (
            "Adds a fourth camera view through your character's eyes on foot and in vehicles.",
            "The option itself costs little, though the new view can change GPU load.",
        ),
        "run.precompile" => (
            "Prepares effects ahead of time without changing how they look.",
            "Preparing more at launch can mean a longer wait but fewer hitches later.",
        ),
        "run.shader_cache" => (
            "Keeps effects ready to reuse across sessions at the same image quality.",
            "A larger cache takes more disk space and can prevent repeat compilation.",
        ),
        "run.warm_objects" => (
            "Preloads effects you have already seen without changing their appearance.",
            "Adds work at startup to avoid pauses the next time those effects appear.",
        ),
        "display.fast_shaders" => (
            "Uses faster shaders designed to keep the same colours, lighting and effects.",
            "Auto can speed up selected effects and On tries all compatible shaders.",
        ),
        _ => return None,
    };
    Some(Impact {
        visual,
        performance,
    })
}
