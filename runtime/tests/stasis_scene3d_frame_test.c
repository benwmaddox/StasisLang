// Exercise the private decoder without a GPU, window, or new runtime export.
#include "../stasis_scene3d.c"
#include <stdio.h>

int stasis_scene3d_prepare(StasisScene3D *s, int target, int atlas) {
    (void)s; (void)target; (void)atlas;
    return 0;
}

void stasis_gfx_release_sprite(int handle) { (void)handle; }
bool stasis_scene3d_render(const StasisScene3D *s) { (void)s; return false; }

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "line %d: %s\n", __LINE__, #expr); return 1; } } while (0)

static bool decode(StasisScene3D *scene, float *frame, int length) {
    static const float vertices[18] = {0};
    memset(scene, 0, sizeof(*scene));
    return decode_scene(scene, vertices, 18, frame, length, 1, 1);
}

int main(void) {
    StasisScene3D s;
    float rotated[] = {
        5, 0,0,0,0,0,20, 2,1,3,1,
        0,3, 1,2,3, 40,1, 30,-60,
        0,3, 4,5,6, 50,2, 90,120,
        7,8,9, 1,2, 0,0,1,1,
        11,10,0,0, 0,0,0,0, 1,2,3,4
    };
    CHECK(decode(&s, rotated, 50));
    CHECK(s.mesh_stride == 9 && s.meshes[16] == 90 && s.meshes[17] == 120);
    CHECK(s.billboards == rotated + 29 && s.billboards[0] == 7);
    CHECK(s.profile && s.prelit && s.cull && s.distance == 10);
    CHECK(s.timing == rotated + 42 && s.timing[0] == -1);
    CHECK(s.stats == rotated + 46 && s.stats[0] == 0 && s.stats[3] == 0);
    CHECK(!decode(&s, rotated, 49));
    rotated[27] = NAN;
    CHECK(!decode(&s, rotated, 50));
    rotated[27] = 90;
    rotated[28] = INFINITY;
    CHECK(!decode(&s, rotated, 50));
    rotated[28] = 120;
    rotated[0] = 6;
    CHECK(!decode(&s, rotated, 50));

    float legacy[30] = {3, 0,0,0,0,0,20, 1,0,3,1, 0,3,1,2,3,90,1};
    CHECK(decode(&s, legacy, 30) && s.mesh_stride == 7 && s.stats == legacy + 26);
    legacy[0] = 2;
    CHECK(decode(&s, legacy, 22) && s.mesh_stride == 7 && s.timing == legacy + 18);
    legacy[0] = 1;
    CHECK(decode(&s, legacy, 18) && s.mesh_stride == 7 && !s.profile);
    float asset[23] = {4, 0,0,0,0,0,1, 0,0,3,1};
    CHECK(decode(&s, asset, 23) && s.geometry_only);
    return 0;
}
