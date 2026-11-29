// Lean compiler output
// Module: Erdos103.SlackFlex
// Imports: public import Init public meta import Init public import Erdos103
#include <lean/lean.h>
#if defined(__clang__)
#pragma clang diagnostic ignored "-Wunused-parameter"
#pragma clang diagnostic ignored "-Wunused-label"
#elif defined(__GNUC__) && !defined(__CLANG__)
#pragma GCC diagnostic ignored "-Wunused-parameter"
#pragma GCC diagnostic ignored "-Wunused-label"
#pragma GCC diagnostic ignored "-Wunused-but-set-variable"
#endif
#ifdef __cplusplus
extern "C" {
#endif
lean_object* l_Fin_cases___redArg(lean_object*, lean_object*, lean_object*);
LEAN_EXPORT lean_object* lp_erdos103_Erdos103_SlackFlex_addPoint___redArg(lean_object*, lean_object*, lean_object*);
LEAN_EXPORT lean_object* lp_erdos103_Erdos103_SlackFlex_addPoint___redArg___boxed(lean_object*, lean_object*, lean_object*);
LEAN_EXPORT lean_object* lp_erdos103_Erdos103_SlackFlex_addPoint(lean_object*, lean_object*, lean_object*, lean_object*);
LEAN_EXPORT lean_object* lp_erdos103_Erdos103_SlackFlex_addPoint___boxed(lean_object*, lean_object*, lean_object*, lean_object*);
LEAN_EXPORT lean_object* lp_erdos103_Erdos103_SlackFlex_addPoint___redArg(lean_object* v_p_1_, lean_object* v_x_2_, lean_object* v_i_3_){
_start:
{
lean_object* v___x_4_; 
v___x_4_ = l_Fin_cases___redArg(v_x_2_, v_p_1_, v_i_3_);
return v___x_4_;
}
}
LEAN_EXPORT lean_object* lp_erdos103_Erdos103_SlackFlex_addPoint___redArg___boxed(lean_object* v_p_5_, lean_object* v_x_6_, lean_object* v_i_7_){
_start:
{
lean_object* v_res_8_; 
v_res_8_ = lp_erdos103_Erdos103_SlackFlex_addPoint___redArg(v_p_5_, v_x_6_, v_i_7_);
lean_dec(v_i_7_);
lean_dec(v_x_6_);
return v_res_8_;
}
}
LEAN_EXPORT lean_object* lp_erdos103_Erdos103_SlackFlex_addPoint(lean_object* v_n_9_, lean_object* v_p_10_, lean_object* v_x_11_, lean_object* v_i_12_){
_start:
{
lean_object* v___x_13_; 
v___x_13_ = l_Fin_cases___redArg(v_x_11_, v_p_10_, v_i_12_);
return v___x_13_;
}
}
LEAN_EXPORT lean_object* lp_erdos103_Erdos103_SlackFlex_addPoint___boxed(lean_object* v_n_14_, lean_object* v_p_15_, lean_object* v_x_16_, lean_object* v_i_17_){
_start:
{
lean_object* v_res_18_; 
v_res_18_ = lp_erdos103_Erdos103_SlackFlex_addPoint(v_n_14_, v_p_15_, v_x_16_, v_i_17_);
lean_dec(v_i_17_);
lean_dec(v_x_16_);
lean_dec(v_n_14_);
return v_res_18_;
}
}
lean_object* runtime_initialize_Init(uint8_t builtin);
lean_object* runtime_initialize_erdos103_Erdos103(uint8_t builtin);
void lean_initialize();
static bool _G_runtime_initialized = false;
LEAN_EXPORT lean_object* runtime_initialize_erdos103_Erdos103_SlackFlex(uint8_t builtin) {
lean_object * res;
if (_G_runtime_initialized) return lean_io_result_mk_ok(lean_box(0));
_G_runtime_initialized = true;
lean_initialize();
res = runtime_initialize_Init(builtin);
if (lean_io_result_is_error(res)) return res;
lean_dec_ref(res);
res = runtime_initialize_erdos103_Erdos103(builtin);
if (lean_io_result_is_error(res)) return res;
lean_dec_ref(res);
return lean_io_result_mk_ok(lean_box(0));
}
lean_object* runtime_initialize_Init(uint8_t builtin);
static bool _G_meta_initialized = false;
LEAN_EXPORT lean_object* meta_initialize_erdos103_Erdos103_SlackFlex(uint8_t builtin) {
lean_object * res;
if (_G_meta_initialized) return lean_io_result_mk_ok(lean_box(0));
_G_meta_initialized = true;
res = runtime_initialize_Init(builtin);
if (lean_io_result_is_error(res)) return res;
lean_dec_ref(res);
return lean_io_result_mk_ok(lean_box(0));
}
lean_object* initialize_Init(uint8_t builtin);
lean_object* initialize_Init(uint8_t builtin);
lean_object* initialize_erdos103_Erdos103(uint8_t builtin);
static bool _G_initialized = false;
LEAN_EXPORT lean_object* initialize_erdos103_Erdos103_SlackFlex(uint8_t builtin) {
lean_object * res;
if (_G_initialized) return lean_io_result_mk_ok(lean_box(0));
_G_initialized = true;
res = initialize_Init(builtin);
if (lean_io_result_is_error(res)) return res;
lean_dec_ref(res);
res = initialize_Init(builtin);
if (lean_io_result_is_error(res)) return res;
lean_dec_ref(res);
res = initialize_erdos103_Erdos103(builtin);
if (lean_io_result_is_error(res)) return res;
lean_dec_ref(res);
res = runtime_initialize_erdos103_Erdos103_SlackFlex(builtin);
if (lean_io_result_is_error(res)) return res;
lean_dec_ref(res);
res = meta_initialize_erdos103_Erdos103_SlackFlex(builtin);
if (lean_io_result_is_error(res)) return res;
lean_dec_ref(res);
return initialize_erdos103_Erdos103_SlackFlex(builtin);
}
#ifdef __cplusplus
}
#endif
