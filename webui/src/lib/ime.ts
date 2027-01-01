/** Whether the key belongs to an input method, as the Enter that confirms a
 *  Japanese conversion. Safari ends the composition before that keydown and
 *  tells it only by the key code. */
export const isComposing = (e: KeyboardEvent): boolean => e.isComposing || e.keyCode === 229;
