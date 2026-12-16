// Compiles naga's D3D12 HLSL with the FXC a Windows player has (d3dcompiler_47.dll), as wgpu-hal does
// with the compiler the client pins. Built with `zig cc -target x86_64-windows-gnu` by ci/fxc-check.sh,
// which runs it from a WSL host through interop.
//
// usage: fxc_check MANIFEST [BUDGET_MS]
// Each manifest line is `<target> <entry> <flags> <path>`: an FXC profile such as ps_5_1, the HLSL entry
// point, D3DCOMPILE_* flags in hex, and an HLSL file path relative to the manifest. Exit status is 0 when
// every shader compiles within the budget, 1 when any fails or takes longer, and 2 when the compiler or a
// file cannot be loaded. Failures are printed with FXC's messages, then the summary lines.
//
// The budget is FXC's CPU time for one compile, in milliseconds (0 turns it off). D3D12 has no pipeline
// cache in wgpu, so a player waits for every one of these compiles on every launch, and FXC's time grows
// much faster than the shader: the 0.3.0 lit material took 94 s here where 0.2.0 took 2 s. CPU time is
// measured, not wall time, so a busy host does not fail the check.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>
#include <d3dcompiler.h>

typedef HRESULT(WINAPI *compile_fn)(LPCVOID, SIZE_T, LPCSTR, const D3D_SHADER_MACRO *, ID3DInclude *, LPCSTR,
                                    LPCSTR, UINT, UINT, ID3DBlob **, ID3DBlob **);

static void print_version(HMODULE lib) {
    wchar_t path[MAX_PATH];
    DWORD len = GetModuleFileNameW(lib, path, MAX_PATH);
    if (len == 0 || len == MAX_PATH) return;
    DWORD ignored = 0;
    DWORD size = GetFileVersionInfoSizeW(path, &ignored);
    void *info = size ? malloc(size) : NULL;
    VS_FIXEDFILEINFO *fixed = NULL;
    UINT fixed_len = 0;
    if (info && GetFileVersionInfoW(path, 0, size, info) &&
        VerQueryValueW(info, L"\\", (void **)&fixed, &fixed_len) && fixed) {
        printf("FXC %ls %u.%u.%u.%u\n", path, HIWORD(fixed->dwFileVersionMS), LOWORD(fixed->dwFileVersionMS),
               HIWORD(fixed->dwFileVersionLS), LOWORD(fixed->dwFileVersionLS));
    } else {
        printf("FXC %ls\n", path);
    }
    free(info);
}

// 0.3.1's slowest shader, the lit material, takes 10 s on a quiet GPU test host and 17 s on a busy one.
#define DEFAULT_BUDGET_MS 30000
#define SLOWEST 5

static unsigned long long cpu_ms(void) {
    FILETIME created, exited, kernel, user;
    if (!GetThreadTimes(GetCurrentThread(), &created, &exited, &kernel, &user)) return 0;
    unsigned long long k = ((unsigned long long)kernel.dwHighDateTime << 32) | kernel.dwLowDateTime;
    unsigned long long u = ((unsigned long long)user.dwHighDateTime << 32) | user.dwLowDateTime;
    return (k + u) / 10000;
}

static char *read_file(const char *path, size_t *len) {
    FILE *file = fopen(path, "rb");
    if (!file) return NULL;
    fseek(file, 0, SEEK_END);
    long size = ftell(file);
    fseek(file, 0, SEEK_SET);
    char *data = size >= 0 ? malloc((size_t)size + 1) : NULL;
    if (data && fread(data, 1, (size_t)size, file) != (size_t)size) {
        free(data);
        data = NULL;
    }
    fclose(file);
    if (data) {
        data[size] = 0;
        *len = (size_t)size;
    }
    return data;
}

static void print_blob(ID3DBlob *blob) {
    if (!blob) return;
    const char *text = blob->lpVtbl->GetBufferPointer(blob);
    // FXC's message is NUL-terminated and ends with a newline.
    printf("%.*s\n", (int)strnlen(text, blob->lpVtbl->GetBufferSize(blob)), text);
}

int main(int argc, char **argv) {
    if (argc != 2 && argc != 3) {
        fprintf(stderr, "usage: fxc_check MANIFEST [BUDGET_MS]\n");
        return 2;
    }
    unsigned long long budget = argc == 3 ? strtoull(argv[2], NULL, 10) : DEFAULT_BUDGET_MS;
    HMODULE lib = LoadLibraryW(L"d3dcompiler_47.dll");
    compile_fn compile = lib ? (compile_fn)(void *)GetProcAddress(lib, "D3DCompile") : NULL;
    if (!compile) {
        fprintf(stderr, "cannot load D3DCompile from d3dcompiler_47.dll (error %lu)\n", GetLastError());
        return 2;
    }
    print_version(lib);

    char base[MAX_PATH];
    snprintf(base, sizeof base, "%s", argv[1]);
    char *slash = strrchr(base, '/');
    char *backslash = strrchr(base, '\\');
    if (backslash > slash) slash = backslash;
    if (slash) slash[1] = 0;
    else base[0] = 0;

    FILE *manifest = fopen(argv[1], "r");
    if (!manifest) {
        fprintf(stderr, "cannot open %s\n", argv[1]);
        return 2;
    }
    char line[2048];
    int total = 0, failed = 0, slow = 0;
    unsigned long long spent = 0;
    struct {
        unsigned long long ms;
        char name[1024 + 256 + 64];
    } slowest[SLOWEST] = {0};
    while (fgets(line, sizeof line, manifest)) {
        char target[32], entry[256], file[1024], path[MAX_PATH + 1024];
        unsigned flags = 0;
        if (line[0] == '#' || line[0] == '\n') continue;
        if (sscanf(line, "%31s %255s %x %1023s", target, entry, &flags, file) != 4) {
            fprintf(stderr, "bad manifest line: %s", line);
            return 2;
        }
        snprintf(path, sizeof path, "%s%s", base, file);
        size_t len = 0;
        char *source = read_file(path, &len);
        if (!source) {
            fprintf(stderr, "cannot read %s\n", path);
            return 2;
        }
        ID3DBlob *code = NULL, *errors = NULL;
        unsigned long long started = cpu_ms();
        HRESULT hr = compile(source, len, file, NULL, NULL, entry, target, flags, 0, &code, &errors);
        unsigned long long ms = cpu_ms() - started;
        total += 1;
        spent += ms;
        if (FAILED(hr)) {
            failed += 1;
            printf("FAIL %s %s %s flags=%x (hr=0x%08lx)\n", file, entry, target, flags, (unsigned long)hr);
            print_blob(errors);
        } else if (budget && ms > budget) {
            slow += 1;
            printf("SLOW %s %s %s flags=%x: %llu ms of FXC CPU time, over the %llu ms budget\n", file, entry,
                   target, flags, ms, budget);
        }
        for (int i = 0; i < SLOWEST; i++) {
            if (ms <= slowest[i].ms) continue;
            memmove(&slowest[i + 1], &slowest[i], (SLOWEST - 1 - i) * sizeof slowest[0]);
            slowest[i].ms = ms;
            snprintf(slowest[i].name, sizeof slowest[i].name, "%s %s flags=%x", file, entry, flags);
            break;
        }
        if (code) code->lpVtbl->Release(code);
        if (errors) errors->lpVtbl->Release(errors);
        free(source);
    }
    fclose(manifest);
    printf("%d of %d shaders failed to compile with FXC\n", failed, total);
    printf("FXC CPU time: %llu ms in total. Slowest:\n", spent);
    for (int i = 0; i < SLOWEST && slowest[i].ms; i++) printf("  %llu ms %s\n", slowest[i].ms, slowest[i].name);
    if (slow) printf("%d of %d shaders took longer than the %llu ms budget\n", slow, total, budget);
    return failed || slow ? 1 : 0;
}
