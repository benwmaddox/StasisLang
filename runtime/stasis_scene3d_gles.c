// Optional Android GPU scene pass. This file is a separate archive member so
// a 2D-only guest does not bring in the GLES3 backend or its shaders.
#include "stasis_scene3d.h"

#include <GLES3/gl3.h>
#include <GLES2/gl2ext.h>
#include <math.h>
#include <string.h>

#define SCENE_PROPERTY "stasis.scene3d.gles.v1"
#define GEOMETRY_PROPERTY "stasis.scene3d.gles.geometry.v1"
#define RAD (0.01745329251994329577f)

// SDL's GLES renderer uses texture row zero as the logical top, including
// for render targets. Invert clip-space Y here, never the source atlas UVs.
#define CAMERA_GLSL \
    "uniform vec3 center; uniform vec4 angles; uniform vec3 units;\n" \
    "vec4 projectPoint(vec3 p, float bias) {\n" \
    "  p -= center; float a = dot(p.xz,angles.yx);\n" \
    "  float toward = a*angles.z+p.y*angles.w+bias;\n" \
    "  float w = 1.0 - toward*units.z;\n" \
    "  return vec4((p.x*angles.x-p.z*angles.y)*units.x,\n" \
    "              (a*angles.w-p.y*angles.z)*units.y,\n" \
    "              units.z > 0.0 ? w-0.02 : -toward/4096.0, w);\n" \
    "}\n"

static const char mesh_vs[] =
    CAMERA_GLSL
    "layout(location=0) in vec3 position; layout(location=1) in vec3 rgb;\n"
    "layout(location=2) in vec3 origin; layout(location=3) in vec4 transform;\n"
    "out vec3 world; out vec3 color;\n"
    "void main() {\n"
    "  float angle = radians(transform.x); vec2 rotation = vec2(cos(angle),sin(angle));\n"
    "  vec3 p = position * transform.y;\n"
    "#ifdef ROTATED\n"
    "  if (transform.x == 36000.0 && transform.z <= -1.0 && transform.z >= -64.0 && transform.w >= 0.0 && transform.w <= 16777215.0) {\n"
    "    highp uint tint = uint(transform.w);\n"
    "    color = rgb * vec3(tint >> 16u, (tint >> 8u) & 255u, tint & 255u) / 255.0;\n"
    "    world = p + origin; gl_Position = projectPoint(world,0.0); return;\n"
    "  }\n"
    "  vec2 tilt = radians(transform.zw), s = sin(tilt), c = cos(tilt);\n"
    "  p.yz = vec2(p.y*c.x-p.z*s.x, p.y*s.x+p.z*c.x);\n"
    "  p.xy = vec2(p.x*c.y-p.y*s.y, p.x*s.y+p.y*c.y);\n"
    "#endif\n"
    "  p.xz = vec2(p.x*rotation.x-p.z*rotation.y, dot(p.xz,rotation.yx));\n"
    "  world = p + origin; color = rgb;\n"
    "  gl_Position = projectPoint(world,0.0);\n"
    "}\n";

static const char mesh_fs[] =
    "precision highp float;\n"
    "in vec3 world; in vec3 color; out vec4 result;\n"
    "uniform bool prelit;\n"
    "void main() {\n"
    "  if (prelit) { result = vec4(color,1.0); return; }\n"
    "  vec3 normal = normalize(cross(dFdx(world),dFdy(world)));\n"
    "  if (gl_FrontFacing) normal = -normal;\n"
    "  float light = 0.62 + 0.42 * clamp(dot(normal,vec3(-0.48,0.84,0.25)),0.0,1.0);\n"
    "  result = vec4(color*light,1.0);\n"
    "}\n";

static const char sprite_vs[] =
    CAMERA_GLSL
    "layout(location=0) in vec3 foot; layout(location=1) in vec2 size;\n"
    "layout(location=2) in vec4 crop; uniform vec4 atlas; out vec2 uv;\n"
    "void main() {\n"
    "  vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);\n"
    "  gl_Position = projectPoint(foot,0.015);\n"
    "  gl_Position.xy += (corner-vec2(0.5,1.0))*units.xy*size;\n"
    "  uv = mix(atlas.xy,atlas.zw,mix(crop.xy,crop.zw,corner));\n"
    "}\n";

static const char sprite_fs[] =
    "precision highp float;\n"
    "in vec2 uv; uniform highp sampler2D image; out vec4 result;\n"
    "void main() {\n"
    "  vec4 c = texture(image,uv); if (c.a < 0.5) discard;\n"
    "  result = vec4(c.rgb,1.0);\n"
    "}\n";

typedef struct {
    GLuint program, vao;
    GLint center, angles, units, atlas, prelit;
} ScenePass;

// Keep the packaged runtime's GLESv2 link interface. Resolve core ES3
// entry points only on creation, in the context that will use the target.
typedef struct {
    PFNGLBINDSAMPLERPROC BindSampler;
    PFNGLBINDVERTEXARRAYPROC BindVertexArray;
    PFNGLCLEARBUFFERFVPROC ClearBufferfv;
    PFNGLDELETESAMPLERSPROC DeleteSamplers;
    PFNGLDELETEVERTEXARRAYSPROC DeleteVertexArrays;
    PFNGLDRAWARRAYSINSTANCEDPROC DrawArraysInstanced;
    PFNGLDRAWELEMENTSINSTANCEDPROC DrawElementsInstanced;
    PFNGLGENSAMPLERSPROC GenSamplers;
    PFNGLGENVERTEXARRAYSPROC GenVertexArrays;
    PFNGLINVALIDATEFRAMEBUFFERPROC InvalidateFramebuffer;
    PFNGLMAPBUFFERRANGEPROC MapBufferRange;
    PFNGLSAMPLERPARAMETERIPROC SamplerParameteri;
    PFNGLUNMAPBUFFERPROC UnmapBuffer;
    PFNGLVERTEXATTRIBDIVISORPROC VertexAttribDivisor;
} SceneGLES3;

static bool load_gles3(SceneGLES3 *api) {
#define LOAD(name, type) do { \
    api->name = (type)SDL_GL_GetProcAddress("gl" #name); \
    if (!api->name) return SDL_SetError("Scene3D requires gl" #name); \
} while (0)
    LOAD(BindSampler, PFNGLBINDSAMPLERPROC);
    LOAD(BindVertexArray, PFNGLBINDVERTEXARRAYPROC);
    LOAD(ClearBufferfv, PFNGLCLEARBUFFERFVPROC);
    LOAD(DeleteSamplers, PFNGLDELETESAMPLERSPROC);
    LOAD(DeleteVertexArrays, PFNGLDELETEVERTEXARRAYSPROC);
    LOAD(DrawArraysInstanced, PFNGLDRAWARRAYSINSTANCEDPROC);
    LOAD(DrawElementsInstanced, PFNGLDRAWELEMENTSINSTANCEDPROC);
    LOAD(GenSamplers, PFNGLGENSAMPLERSPROC);
    LOAD(GenVertexArrays, PFNGLGENVERTEXARRAYSPROC);
    LOAD(InvalidateFramebuffer, PFNGLINVALIDATEFRAMEBUFFERPROC);
    LOAD(MapBufferRange, PFNGLMAPBUFFERRANGEPROC);
    LOAD(SamplerParameteri, PFNGLSAMPLERPARAMETERIPROC);
    LOAD(UnmapBuffer, PFNGLUNMAPBUFFERPROC);
    LOAD(VertexAttribDivisor, PFNGLVERTEXATTRIBDIVISORPROC);
#undef LOAD
    return true;
}

// One elapsed query spans both passes. Nesting another elapsed query for
// billboards would be invalid on GLES. Keep the profiler entirely opt-in.
enum { TIMER_SLOTS = 8 };
typedef struct {
    PFNGLDELETEQUERIESEXTPROC DeleteQueries;
    PFNGLBEGINQUERYEXTPROC BeginQuery;
    PFNGLENDQUERYEXTPROC EndQuery;
    PFNGLGETQUERYIVEXTPROC GetQueryiv;
    PFNGLGETQUERYOBJECTUIVEXTPROC GetQueryObjectuiv;
    PFNGLGETQUERYOBJECTUI64VEXTPROC GetQueryObjectui64v;
    GLuint ids[TIMER_SLOTS];
    int triangles[TIMER_SLOTS], billboards[TIMER_SLOTS];
    int head, pending;
    unsigned epoch;
} SceneTimers;

// Reading GPU_DISJOINT clears a context-wide flag. Invalidate other targets
// on this render thread as well if any one of them observes a clock reset.
static _Thread_local unsigned timer_epoch;

static SceneTimers *create_timers(void) {
    if (!SDL_GL_ExtensionSupported("GL_EXT_disjoint_timer_query")) return NULL;
    SceneTimers *q = SDL_calloc(1, sizeof(*q));
    if (!q) return NULL;
    PFNGLGENQUERIESEXTPROC gen = (PFNGLGENQUERIESEXTPROC)SDL_GL_GetProcAddress("glGenQueriesEXT");
#define TIMER_LOAD(name, type) q->name = (type)SDL_GL_GetProcAddress("gl" #name "EXT")
    TIMER_LOAD(DeleteQueries, PFNGLDELETEQUERIESEXTPROC);
    TIMER_LOAD(BeginQuery, PFNGLBEGINQUERYEXTPROC);
    TIMER_LOAD(EndQuery, PFNGLENDQUERYEXTPROC);
    TIMER_LOAD(GetQueryiv, PFNGLGETQUERYIVEXTPROC);
    TIMER_LOAD(GetQueryObjectuiv, PFNGLGETQUERYOBJECTUIVEXTPROC);
    TIMER_LOAD(GetQueryObjectui64v, PFNGLGETQUERYOBJECTUI64VEXTPROC);
#undef TIMER_LOAD
    if (gen && q->DeleteQueries && q->BeginQuery && q->EndQuery && q->GetQueryiv &&
        q->GetQueryObjectuiv && q->GetQueryObjectui64v) {
        GLint bits = 0;
        q->GetQueryiv(GL_TIME_ELAPSED_EXT, GL_QUERY_COUNTER_BITS_EXT, &bits);
        if (glGetError() == GL_NO_ERROR && bits > 0) {
            gen(TIMER_SLOTS, q->ids);
            if (glGetError() == GL_NO_ERROR && q->ids[0]) return q;
        }
    }
    SDL_free(q);
    return NULL;
}

typedef struct {
    SDL_GLContext context;
    SceneGLES3 api;
    SceneTimers *timers;
    bool checked_timers;
    GLuint framebuffer, depth, sampler, instances;
    ScenePass meshes, rotated_meshes, sprites;
    int instance_capacity;
} SceneTarget;

static bool begin_timer(SceneTarget *t, const StasisScene3D *s) {
    if (!t->checked_timers) {
        t->checked_timers = true;
        t->timers = create_timers();
    }
    SceneTimers *q = t->timers;
    if (!q) return false;
    GLint active = 0;
    q->GetQueryiv(GL_TIME_ELAPSED_EXT, GL_CURRENT_QUERY_EXT, &active);
    if (glGetError() != GL_NO_ERROR || active) return false;

    int newest = -1;
    while (q->pending) {
        GLuint ready = 0;
        q->GetQueryObjectuiv(q->ids[q->head], GL_QUERY_RESULT_AVAILABLE_EXT, &ready);
        if (!ready) break;
        newest = q->head;
        q->head = (q->head + 1) % TIMER_SLOTS;
        --q->pending;
    }
    GLint disjoint = 0;
    glGetIntegerv(GL_GPU_DISJOINT_EXT, &disjoint);
    if (glGetError() != GL_NO_ERROR) return false;
    if (disjoint) ++timer_epoch;
    if (q->epoch != timer_epoch) {
        q->epoch = timer_epoch;
        q->pending = 0;
    } else if (newest >= 0) {
        GLuint64 ns = 0;
        q->GetQueryObjectui64v(q->ids[newest], GL_QUERY_RESULT_EXT, &ns);
        if (glGetError() == GL_NO_ERROR) {
            s->timing[0] = (float)((double)ns / 1000000.0);
            s->timing[1] = -1.0f;
            s->timing[2] = (float)q->triangles[newest];
            s->timing[3] = (float)q->billboards[newest];
        }
    }
    if (q->pending == TIMER_SLOTS) return false;
    const int slot = (q->head + q->pending) % TIMER_SLOTS;
    int triangles = 0;
    for (int i = 0; i < s->mesh_count; ++i) triangles += (int)s->meshes[i * s->mesh_stride + 1] / 3;
    q->triangles[slot] = triangles;
    q->billboards[slot] = s->billboard_count;
    q->BeginQuery(GL_TIME_ELAPSED_EXT, q->ids[slot]);
    return glGetError() == GL_NO_ERROR;
}

static void SDLCALL destroy_target(void *userdata, void *value) {
    (void)userdata;
    SceneTarget *t = value;
    const SceneGLES3 *api = &t->api;
    // SDL may tear down texture properties after the context has been lost.
    // Never delete old names in a replacement context.
    if (t->context == SDL_GL_GetCurrentContext()) {
        if (t->timers) t->timers->DeleteQueries(TIMER_SLOTS, t->timers->ids);
        glDeleteFramebuffers(1, &t->framebuffer);
        glDeleteRenderbuffers(1, &t->depth);
        api->DeleteSamplers(1, &t->sampler);
        api->DeleteVertexArrays(1, &t->meshes.vao);
        api->DeleteVertexArrays(1, &t->sprites.vao);
        glDeleteBuffers(1, &t->instances);
        if (t->meshes.program) glDeleteProgram(t->meshes.program);
        if (t->rotated_meshes.program) glDeleteProgram(t->rotated_meshes.program);
        if (t->sprites.program) glDeleteProgram(t->sprites.program);
    }
    SDL_free(t->timers);
    SDL_free(t);
}

static GLuint compile_stage(GLenum kind, const char *source, bool rotated) {
    GLuint shader = glCreateShader(kind);
    if (!shader) return 0;
    const char *parts[] = {"#version 300 es\n", rotated ? "#define ROTATED\n" : "", source};
    glShaderSource(shader, 3, parts, NULL);
    glCompileShader(shader);
    GLint ok = 0;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[1024] = {0};
        glGetShaderInfoLog(shader, sizeof(log), NULL, log);
        SDL_SetError("Scene3D GLES shader failed: %s", log);
        glDeleteShader(shader);
        return 0;
    }
    return shader;
}

static bool init_pass(const SceneGLES3 *api, ScenePass *pass, bool sprites, bool rotated) {
    GLuint vs = compile_stage(GL_VERTEX_SHADER, sprites ? sprite_vs : mesh_vs, rotated);
    if (!vs) return false;
    GLuint fs = compile_stage(GL_FRAGMENT_SHADER, sprites ? sprite_fs : mesh_fs, false);
    GLuint program = fs ? glCreateProgram() : 0;
    if (program) {
        glAttachShader(program, vs);
        glAttachShader(program, fs);
        glLinkProgram(program);
        glDetachShader(program, vs);
        glDetachShader(program, fs);
    }
    glDeleteShader(vs);
    if (fs) glDeleteShader(fs);
    if (!program) return false;
    GLint linked = 0;
    glGetProgramiv(program, GL_LINK_STATUS, &linked);
    if (!linked) {
        char log[1024] = {0};
        glGetProgramInfoLog(program, sizeof(log), NULL, log);
        glDeleteProgram(program);
        return SDL_SetError("Scene3D GLES program failed: %s", log);
    }
    pass->program = program;
    pass->center = glGetUniformLocation(program, "center");
    pass->angles = glGetUniformLocation(program, "angles");
    pass->units = glGetUniformLocation(program, "units");
    pass->prelit = glGetUniformLocation(program, "prelit");
    if (sprites) {
        api->GenVertexArrays(1, &pass->vao);
        api->BindVertexArray(pass->vao);
        pass->atlas = glGetUniformLocation(program, "atlas");
        for (GLuint i = 0; i < 3; ++i) glEnableVertexAttribArray(i);
    }
    if (glGetError() == GL_NO_ERROR) return true;
    api->DeleteVertexArrays(1, &pass->vao);
    glDeleteProgram(program);
    memset(pass, 0, sizeof(*pass));
    return SDL_SetError("Scene3D GLES vertex layout failed");
}

static void instance_attribute(GLuint location, GLint size, GLsizei stride, uintptr_t offset) {
    glVertexAttribPointer(location, size, GL_FLOAT, GL_FALSE, stride * sizeof(float),
                          (const void *)(offset * sizeof(float)));
}

static void bind_pass(const SceneGLES3 *api, const StasisScene3D *s, const ScenePass *pass) {
    const float *c = s->camera;
    const float yaw = c[3] * RAD, tilt = c[4] * RAD;
    glUseProgram(pass->program);
    if (pass->prelit >= 0) glUniform1i(pass->prelit, s->prelit);
    glUniform3fv(pass->center, 1, c);
    glUniform4f(pass->angles, cosf(yaw), sinf(yaw), cosf(tilt), sinf(tilt));
    glUniform3f(pass->units, 2.0f * c[5] / s->width, 2.0f * c[5] / s->height,
                s->distance > 0 ? 1.0f / s->distance : 0.0f);
    if (pass->vao) api->BindVertexArray(pass->vao);
}

// FlushRenderer invalidates SDL's cached state. Also restore the actual
// bindings and tests so subsequent SDL and native draws never inherit ours.
static const GLenum toggles[] = {
    GL_BLEND, GL_CULL_FACE, GL_SCISSOR_TEST, GL_STENCIL_TEST, GL_POLYGON_OFFSET_FILL,
    GL_RASTERIZER_DISCARD, GL_SAMPLE_COVERAGE, GL_SAMPLE_ALPHA_TO_COVERAGE, GL_DEPTH_TEST
};

typedef struct {
    GLint fbo, rbo, program, vao, array, viewport[4], depth_func, front_face;
    GLint active_texture, texture, sampler, cull_mode;
    GLboolean color_mask[4], depth_mask, enabled[SDL_arraysize(toggles)];
    GLfloat depth_range[2];
} SceneState;

static void save_state(SceneState *state, bool sprites, bool cull) {
    glGetIntegerv(GL_DRAW_FRAMEBUFFER_BINDING, &state->fbo);
    glGetIntegerv(GL_RENDERBUFFER_BINDING, &state->rbo);
    glGetIntegerv(GL_CURRENT_PROGRAM, &state->program);
    glGetIntegerv(GL_VERTEX_ARRAY_BINDING, &state->vao);
    glGetIntegerv(GL_ARRAY_BUFFER_BINDING, &state->array);
    glGetIntegerv(GL_VIEWPORT, state->viewport);
    glGetIntegerv(GL_DEPTH_FUNC, &state->depth_func);
    glGetIntegerv(GL_FRONT_FACE, &state->front_face);
    if (cull) glGetIntegerv(GL_CULL_FACE_MODE, &state->cull_mode);
    glGetBooleanv(GL_COLOR_WRITEMASK, state->color_mask);
    glGetBooleanv(GL_DEPTH_WRITEMASK, &state->depth_mask);
    glGetFloatv(GL_DEPTH_RANGE, state->depth_range);
    if (sprites) {
        glGetIntegerv(GL_ACTIVE_TEXTURE, &state->active_texture);
        glActiveTexture(GL_TEXTURE0);
        glGetIntegerv(GL_TEXTURE_BINDING_2D, &state->texture);
        glGetIntegerv(GL_SAMPLER_BINDING, &state->sampler);
    }
    for (size_t i = 0; i < SDL_arraysize(toggles); ++i) {
        state->enabled[i] = glIsEnabled(toggles[i]);
        if (toggles[i] == GL_DEPTH_TEST) glEnable(toggles[i]);
        else if (state->enabled[i]) glDisable(toggles[i]);
    }
}

static void restore_state(const SceneGLES3 *api, const SceneState *state, bool sprites, bool cull) {
    glBindFramebuffer(GL_DRAW_FRAMEBUFFER, state->fbo);
    glBindRenderbuffer(GL_RENDERBUFFER, state->rbo);
    glUseProgram(state->program);
    api->BindVertexArray(state->vao);
    glBindBuffer(GL_ARRAY_BUFFER, state->array);
    glViewport(state->viewport[0], state->viewport[1], state->viewport[2], state->viewport[3]);
    glDepthFunc(state->depth_func);
    glFrontFace(state->front_face);
    if (cull) glCullFace(state->cull_mode);
    glColorMask(state->color_mask[0], state->color_mask[1], state->color_mask[2], state->color_mask[3]);
    glDepthMask(state->depth_mask);
    glDepthRangef(state->depth_range[0], state->depth_range[1]);
    if (sprites) {
        glBindTexture(GL_TEXTURE_2D, state->texture);
        api->BindSampler(0, state->sampler);
        glActiveTexture(state->active_texture);
    }
    for (size_t i = 0; i < SDL_arraysize(toggles); ++i) {
        if (state->enabled[i]) glEnable(toggles[i]);
        else if (toggles[i] == GL_DEPTH_TEST || (cull && toggles[i] == GL_CULL_FACE)) glDisable(toggles[i]);
    }
}

static GLuint texture_id(SDL_Texture *tex) {
    return (GLuint)SDL_GetNumberProperty(SDL_GetTextureProperties(tex),
                                         SDL_PROP_TEXTURE_OPENGLES2_TEXTURE_NUMBER, 0);
}

static SceneTarget *new_target(const StasisScene3D *s, SDL_PropertiesID props, GLuint color, const SceneGLES3 *api) {
    SceneTarget *t = SDL_calloc(1, sizeof(*t));
    if (!t) return NULL;
    t->context = SDL_GL_GetCurrentContext();
    t->api = *api;
    glGenFramebuffers(1, &t->framebuffer);
    glBindFramebuffer(GL_DRAW_FRAMEBUFFER, t->framebuffer);
    glFramebufferTexture2D(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, color, 0);
    glGenRenderbuffers(1, &t->depth);
    glBindRenderbuffer(GL_RENDERBUFFER, t->depth);
    glRenderbufferStorage(GL_RENDERBUFFER, GL_DEPTH_COMPONENT24, s->width, s->height);
    glFramebufferRenderbuffer(GL_DRAW_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, t->depth);
    if (glCheckFramebufferStatus(GL_DRAW_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE ||
        glGetError() != GL_NO_ERROR) {
        destroy_target(NULL, t);
        SDL_SetError("Scene3D GLES framebuffer is incomplete");
        return NULL;
    }
    if (!SDL_SetPointerPropertyWithCleanup(props, SCENE_PROPERTY, t, destroy_target, NULL)) return NULL;
    return t;
}

// The VAO owns both static buffer bindings. Attaching it to the geometry
// owner lets different views reuse an upload, including after view resize.
typedef struct {
    SDL_GLContext context;
    PFNGLDELETEVERTEXARRAYSPROC DeleteVertexArrays;
    GLuint vao, vertices, indices;
    int count, unique;
} SceneGeometry;

static void SDLCALL destroy_geometry(void *userdata, void *value) {
    (void)userdata;
    SceneGeometry *g = value;
    if (g->context == SDL_GL_GetCurrentContext()) {
        g->DeleteVertexArrays(1, &g->vao);
        glDeleteBuffers(1, &g->vertices);
        glDeleteBuffers(1, &g->indices);
    }
    SDL_free(g);
}

static bool prepare_geometry(const StasisScene3D *s, const SceneGLES3 *api, SceneGeometry **out) {
    SDL_PropertiesID props = SDL_GetTextureProperties(s->geometry_target ? s->geometry_target : s->target);
    SceneGeometry *g = SDL_GetPointerProperty(props, GEOMETRY_PROPERTY, NULL);
    if (!s->vertex_count) {
        if (s->upload && g) SDL_ClearProperty(props, GEOMETRY_PROPERTY);
        return true;
    }
    if (!s->upload) {
        if (!g || g->context != SDL_GL_GetCurrentContext() || g->count != s->vertex_count)
            return SDL_SetError("Scene3D GLES geometry is not resident");
    } else {
        // Keep the previous resident buffers intact if a replacement fails.
        g = SDL_calloc(1, sizeof(*g));
        if (!g) return false;
        g->context = SDL_GL_GetCurrentContext();
        g->DeleteVertexArrays = api->DeleteVertexArrays;
        g->count = s->vertex_count;
        g->unique = s->indices ? s->unique_count : s->vertex_count;
        api->GenVertexArrays(1, &g->vao);
        api->BindVertexArray(g->vao);
        glGenBuffers(1, &g->vertices);
        glBindBuffer(GL_ARRAY_BUFFER, g->vertices);
        glBufferData(GL_ARRAY_BUFFER, (GLsizeiptr)g->unique * 6 * sizeof(float),
                     s->vertices, GL_STATIC_DRAW);
        glVertexAttribPointer(0, 3, GL_FLOAT, GL_FALSE, 6 * sizeof(float), NULL);
        glVertexAttribPointer(1, 3, GL_FLOAT, GL_FALSE, 6 * sizeof(float), (const void *)(3 * sizeof(float)));
        for (GLuint i = 0; i < 4; ++i) glEnableVertexAttribArray(i);
        if (s->indices) {
            glGenBuffers(1, &g->indices);
            glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, g->indices);
            glBufferData(GL_ELEMENT_ARRAY_BUFFER, (GLsizeiptr)g->count * sizeof(uint32_t),
                         s->indices, GL_STATIC_DRAW);
        }
        if (glGetError() != GL_NO_ERROR || !g->vao || !g->vertices || (s->indices && !g->indices)) {
            destroy_geometry(NULL, g);
            return SDL_SetError("Scene3D GLES geometry upload failed");
        }
        if (!SDL_SetPointerPropertyWithCleanup(props, GEOMETRY_PROPERTY, g, destroy_geometry, NULL))
            return false;
    }
    if (s->stats) {
        s->stats[0] = (float)g->unique;
        s->stats[1] = (float)(g->unique * 6 * sizeof(float) + (g->indices ? g->count * sizeof(uint32_t) : 0));
        if (s->upload) s->stats[2] = s->stats[1];
    }
    *out = g;
    return true;
}

static bool prepare(const StasisScene3D *s, SceneTarget *t) {
    const SceneGLES3 *api = &t->api;
    const bool rotated = s->mesh_stride == STASIS_ROTATED_MESH_WORDS;
    ScenePass *mesh_pass = rotated ? &t->rotated_meshes : &t->meshes;
    if (s->mesh_count && !mesh_pass->program && !init_pass(api, mesh_pass, false, rotated)) return false;
    const int mesh_words = s->mesh_stride * s->mesh_count;
    const int sprite_words = 9 * s->billboard_count;
    const int words = mesh_words + sprite_words;
    if (!words) return true;
    if (s->billboard_count && !t->sprites.program) {
        if (!init_pass(api, &t->sprites, true, false)) return false;
        api->GenSamplers(1, &t->sampler);
        api->SamplerParameteri(t->sampler, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
        api->SamplerParameteri(t->sampler, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
        api->SamplerParameteri(t->sampler, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        api->SamplerParameteri(t->sampler, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    }
    // Both instanced passes share one streamed upload, with no staging arrays.
    if (!t->instances) glGenBuffers(1, &t->instances);
    glBindBuffer(GL_ARRAY_BUFFER, t->instances);
    if (words > t->instance_capacity) {
        int capacity = 64;
        while (capacity < words) capacity *= 2;
        glBufferData(GL_ARRAY_BUFFER, (GLsizeiptr)capacity * sizeof(float), NULL, GL_STREAM_DRAW);
        if (glGetError() != GL_NO_ERROR) return SDL_SetError("Scene3D GLES instance buffer failed");
        t->instance_capacity = capacity;
    }
    float *dest = api->MapBufferRange(GL_ARRAY_BUFFER, 0, (GLsizeiptr)words * sizeof(float),
                                   GL_MAP_WRITE_BIT | GL_MAP_INVALIDATE_BUFFER_BIT);
    if (!dest) return SDL_SetError("Scene3D GLES instance mapping failed");
    if (mesh_words) memcpy(dest, s->meshes, mesh_words * sizeof(float));
    if (sprite_words) memcpy(dest + mesh_words, s->billboards, sprite_words * sizeof(float));
    if (!api->UnmapBuffer(GL_ARRAY_BUFFER)) return SDL_SetError("Scene3D GLES instance upload failed");
    if (s->stats) s->stats[2] += (float)(words * sizeof(float));
    return true;
}

bool stasis_scene3d_render(const StasisScene3D *s) {
    const char *name = SDL_GetRendererName(s->renderer);
    if (!name || strcmp(name, "opengles2") || !SDL_GL_GetCurrentContext() ||
        (!s->geometry_only && (!s->target || s->target->format != SDL_PIXELFORMAT_RGBA32))) {
        return SDL_SetError("Scene3D requires the SDL opengles2 renderer and an RGBA32 target");
    }
    const char *version = (const char *)glGetString(GL_VERSION);
    if (!version || strncmp(version, "OpenGL ES 3.", 12)) return SDL_SetError("Scene3D requires GLES 3");
    if (s->stats) memset(s->stats, 0, 4 * sizeof(float));
    SceneGeometry *geometry = NULL;
    SceneGLES3 initial;
    if (s->geometry_only) {
        if ((!s->geometry_target && !s->target) || !load_gles3(&initial)) return false;
        GLint vao, array;
        glGetIntegerv(GL_VERTEX_ARRAY_BINDING, &vao);
        glGetIntegerv(GL_ARRAY_BUFFER_BINDING, &array);
        const bool success = prepare_geometry(s, &initial, &geometry);
        initial.BindVertexArray(vao);
        glBindBuffer(GL_ARRAY_BUFFER, array);
        return success;
    }
    const bool sprites = s->billboard_count > 0;
    const bool cull = s->mesh_count && s->cull;
    const GLuint color = texture_id(s->target);
    const GLuint atlas = sprites && s->atlas ? texture_id(s->atlas) : 0;
    if (!color || (sprites && (!atlas || atlas == color || s->atlas->format != SDL_PIXELFORMAT_RGBA32))) {
        return SDL_SetError("Scene3D requires distinct native RGBA32 textures");
    }
    SDL_PropertiesID props = SDL_GetTextureProperties(s->target);
    SceneTarget *t = SDL_GetPointerProperty(props, SCENE_PROPERTY, NULL);
    if (t && t->context != SDL_GL_GetCurrentContext()) return SDL_SetError("Stale Scene3D GLES context");
    if (!t && !load_gles3(&initial)) return false;
    const SceneGLES3 *api = t ? &t->api : &initial;
    SceneState old;
    save_state(&old, sprites, cull);
    if (!t) t = new_target(s, props, color, api);
    bool success = t && prepare_geometry(s, api, &geometry) && prepare(s, t);
    if (success) {
        glBindFramebuffer(GL_DRAW_FRAMEBUFFER, t->framebuffer);
        glViewport(0, 0, s->width, s->height);
        glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        glDepthMask(GL_TRUE);
        glDepthFunc(GL_LESS);
        glDepthRangef(0.0f, 1.0f);
        // The texture's inverted clip-space Y makes outward CCW faces clockwise.
        glFrontFace(GL_CW);
        const GLfloat transparent[] = {0, 0, 0, 0};
        const GLfloat far_plane = 1.0f;
        const bool profiling = s->profile && s->timing;
        if (!profiling && t->timers) t->timers->pending = 0;
        if (profiling && glGetError() != GL_NO_ERROR) success = SDL_SetError("Scene3D GLES setup failed");
        const bool timed = profiling && success && begin_timer(t, s);
        api->ClearBufferfv(GL_COLOR, 0, transparent);
        api->ClearBufferfv(GL_DEPTH, 0, &far_plane);
        if (s->mesh_count) {
            if (cull) {
                glCullFace(GL_BACK);
                glEnable(GL_CULL_FACE);
            }
            const int stride = s->mesh_stride;
            bind_pass(api, s, stride == STASIS_ROTATED_MESH_WORDS ? &t->rotated_meshes : &t->meshes);
            api->BindVertexArray(geometry->vao);
            // Android's GLES translator can lose divisors across SDL draws.
            // Restore the layout once per pass, never once per instance.
            for (GLuint j = 0; j < 4; ++j) api->VertexAttribDivisor(j, j >= 2 ? 1 : 0);
            for (int i = 0; i < s->mesh_count;) {
                const float *m = &s->meshes[i * stride];
                int end = i + 1;
                while (end < s->mesh_count && s->meshes[end * stride] == m[0] &&
                       s->meshes[end * stride + 1] == m[1]) ++end;
                instance_attribute(2, 3, stride, i * stride + 2);
                instance_attribute(3, stride - 5, stride, i * stride + 5);
                if (geometry->indices) {
                    const uintptr_t offset = (uintptr_t)m[0] * sizeof(uint32_t);
                    api->DrawElementsInstanced(GL_TRIANGLES, (GLsizei)m[1], GL_UNSIGNED_INT,
                                               (const void *)offset, end - i);
                } else {
                    api->DrawArraysInstanced(GL_TRIANGLES, (GLint)m[0], (GLsizei)m[1], end - i);
                }
                if (s->stats) ++s->stats[3];
                i = end;
            }
            if (cull) glDisable(GL_CULL_FACE);
        }
        if (sprites) {
            bind_pass(api, s, &t->sprites);
            for (GLuint j = 0; j < 3; ++j) api->VertexAttribDivisor(j, 1);
            const uintptr_t base = s->mesh_count * s->mesh_stride;
            instance_attribute(0, 3, 9, base);
            instance_attribute(1, 2, 9, base + 3);
            instance_attribute(2, 4, 9, base + 5);
            glUniform4f(t->sprites.atlas, s->u0, s->v0, s->u1, s->v1);
            glBindTexture(GL_TEXTURE_2D, atlas);
            api->BindSampler(0, t->sampler);
            api->DrawArraysInstanced(GL_TRIANGLE_STRIP, 0, 4, s->billboard_count);
            if (s->stats) ++s->stats[3];
        }
        // Nothing samples the depth buffer after this pass. Tile GPUs may
        // discard it on chip instead of writing it back to system memory.
        const GLenum discard = GL_DEPTH_ATTACHMENT;
        api->InvalidateFramebuffer(GL_DRAW_FRAMEBUFFER, 1, &discard);
        if (glGetError() != GL_NO_ERROR) success = SDL_SetError("Scene3D GLES draw failed");
        if (timed) {
            t->timers->EndQuery(GL_TIME_ELAPSED_EXT);
            if (glGetError() == GL_NO_ERROR && success) ++t->timers->pending;
        }
    }
    restore_state(api, &old, sprites, cull);
    return success;
}
