import React, { useEffect, useImperativeHandle, useRef, useState, type Ref } from 'react';
import {
  Animated,
  Keyboard,
  KeyboardAvoidingView,
  PanResponder,
  Platform,
  StyleSheet,
  Text,
  TextInput,
  TouchableOpacity,
  View,
  useWindowDimensions,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTheme } from '../theme';
import { clamp, touchDist } from '../utils/gesture';
import {
  CAPTION_COLORS,
  CAPTION_FONTS,
  CAPTION_FONT_LABELS,
  DEFAULT_BAR,
  boldTextStyle,
  buildCaptionMeta,
  captionStyles,
  type CaptionMeta,
  type CaptionStyle,
} from './Caption';
import { PillSelector, type PillOption } from './ui';

/** Releasing a dragged caption above this y (px) deletes it. */
const DELETE_Y = 130;
const CAPTION_MAX_LENGTH = 100;

const STYLE_OPTIONS: readonly PillOption<CaptionStyle>[] = [
  { label: 'BAR', value: 'bar' },
  { label: 'BOLD', value: 'bold' },
];

export type CaptionMode =
  { kind: 'idle' } | { kind: 'editing' } | { kind: 'dragging'; nearDelete: boolean };

export interface CaptionResult {
  caption: string;
  captionMeta: CaptionMeta | null;
}

export interface CaptionEditorHandle {
  toggleEditing: () => void;
  buildResult: () => CaptionResult;
}

export interface CaptionEditorProps {
  ref?: Ref<CaptionEditorHandle>;
  onEditingChange?: (active: boolean) => void;
}

export function CaptionEditor({ ref, onEditingChange }: CaptionEditorProps) {
  const { colors, spacing, radius } = useTheme();
  const { width: W, height: H } = useWindowDimensions();
  const insets = useSafeAreaInsets();

  const [caption, setCaption] = useState('');
  const [style, setStyle] = useState<CaptionStyle>('bar');
  const [fontIdx, setFontIdx] = useState(0);
  const [colorIdx, setColorIdx] = useState(0);
  const [mode, setMode] = useState<CaptionMode>({ kind: 'idle' });
  const [keyboardVisible, setKeyboardVisible] = useState(false);

  // Refs mirrored from render state/dimensions so PanResponder handlers never read stale closures.
  const widthRef = useRef(W);
  const heightRef = useRef(H);
  const modeRef = useRef(mode);
  const nearDeleteRef = useRef(false);

  useEffect(() => {
    widthRef.current = W;
    heightRef.current = H;
  }, [W, H]);

  useEffect(() => {
    modeRef.current = mode;
  }, [mode]);

  // The caption's transform, animated for rendering and mirrored into refs to read at send time.
  const barY = useRef(new Animated.Value(DEFAULT_BAR.y * H)).current;
  const boldPan = useRef(new Animated.ValueXY({ x: 0, y: 0 })).current; // px from the screen center
  const boldRot = useRef(new Animated.Value(0)).current; // radians
  const boldScale = useRef(new Animated.Value(1)).current;
  const barYVal = useRef(DEFAULT_BAR.y * H);
  const boldPanVal = useRef({ x: 0, y: 0 });
  const boldRotVal = useRef(0);
  const boldScaleVal = useRef(1);

  useEffect(() => {
    const a = barY.addListener(({ value }) => {
      barYVal.current = value;
    });
    const b = boldPan.addListener(v => {
      boldPanVal.current = v;
    });
    const c = boldRot.addListener(({ value }) => {
      boldRotVal.current = value;
    });
    const d = boldScale.addListener(({ value }) => {
      boldScaleVal.current = value;
    });
    return () => {
      barY.removeListener(a);
      boldPan.removeListener(b);
      boldRot.removeListener(c);
      boldScale.removeListener(d);
    };
  }, [barY, boldPan, boldRot, boldScale]);

  useEffect(() => {
    const showSub = Keyboard.addListener(
      Platform.OS === 'ios' ? 'keyboardWillShow' : 'keyboardDidShow',
      () => setKeyboardVisible(true),
    );
    const hideSub = Keyboard.addListener(
      Platform.OS === 'ios' ? 'keyboardWillHide' : 'keyboardDidHide',
      () => {
        setKeyboardVisible(false);
        setMode(m => (m.kind === 'editing' ? { kind: 'idle' } : m));
      },
    );
    return () => {
      showSub.remove();
      hideSub.remove();
    };
  }, []);

  const isEditing = mode.kind === 'editing';
  const isDragging = mode.kind === 'dragging';
  const nearDelete = mode.kind === 'dragging' && mode.nearDelete;
  const controlsHidden = isEditing || keyboardVisible;

  useEffect(() => {
    onEditingChange?.(controlsHidden);
  }, [controlsHidden, onEditingChange]);

  const deleteCaption = () => {
    setCaption('');
    setStyle('bar');
    setFontIdx(0);
    setColorIdx(0);
    barY.setValue(DEFAULT_BAR.y * heightRef.current);
    boldPan.setValue({ x: 0, y: 0 });
    boldRot.setValue(0);
    boldScale.setValue(1);
    setMode({ kind: 'idle' });
  };

  const hoverDelete = (yPx: number) => {
    const near = yPx < DELETE_Y;
    if (near !== nearDeleteRef.current) {
      nearDeleteRef.current = near;
      setMode({ kind: 'dragging', nearDelete: near });
    }
  };

  const endDrag = (wasTap: boolean) => {
    if (nearDeleteRef.current) {
      nearDeleteRef.current = false;
      deleteCaption();
      return;
    }
    setMode(wasTap ? { kind: 'editing' } : { kind: 'idle' });
  };

  const cancelDrag = () => {
    nearDeleteRef.current = false;
    setMode({ kind: 'idle' });
  };

  const gestureCallbacksRef = useRef({ hoverDelete, endDrag, cancelDrag });
  useEffect(() => {
    gestureCallbacksRef.current = { hoverDelete, endDrag, cancelDrag };
  });

  // Bar caption: drag vertically; a tap re-edits.
  const barMoved = useRef(false);
  const barStartY = useRef(0);
  const barPan = useRef(
    PanResponder.create({
      onStartShouldSetPanResponder: () => true,
      onPanResponderGrant: () => {
        barStartY.current = barYVal.current;
        barMoved.current = false;
        nearDeleteRef.current = false;
        setMode({ kind: 'dragging', nearDelete: false });
      },
      onPanResponderMove: (_e, gs) => {
        if (Math.abs(gs.dy) > 4) barMoved.current = true;
        const top = clamp(barStartY.current + gs.dy, 60, heightRef.current - 140);
        barY.setValue(top);
        gestureCallbacksRef.current.hoverDelete(top);
      },
      onPanResponderRelease: () => gestureCallbacksRef.current.endDrag(!barMoved.current),
      onPanResponderTerminate: () => gestureCallbacksRef.current.cancelDrag(),
    }),
  ).current;

  // Bold caption: one finger pans, two pinch and rotate; a tap re-edits.
  const boldMoved = useRef(false);
  const boldStart = useRef({
    x: 0,
    y: 0,
    rot: 0,
    angle: 0,
    scale: 1,
    dist: 0,
    mode: '' as '' | 'pan' | 'pinch',
  });
  const boldPanResponder = useRef(
    PanResponder.create({
      onStartShouldSetPanResponder: () => true,
      onPanResponderGrant: () => {
        boldStart.current = {
          x: boldPanVal.current.x,
          y: boldPanVal.current.y,
          rot: boldRotVal.current,
          angle: 0,
          scale: boldScaleVal.current,
          dist: 0,
          mode: '',
        };
        boldMoved.current = false;
        nearDeleteRef.current = false;
        setMode({ kind: 'dragging', nearDelete: false });
      },
      onPanResponderMove: (e, gs) => {
        const touches = e.nativeEvent.touches;
        if (touches.length >= 2) {
          const ang = Math.atan2(
            touches[1].pageY - touches[0].pageY,
            touches[1].pageX - touches[0].pageX,
          );
          const dist = touchDist(touches);
          if (boldStart.current.mode !== 'pinch') {
            boldStart.current.mode = 'pinch';
            boldStart.current.angle = ang;
            boldStart.current.rot = boldRotVal.current;
            boldStart.current.dist = dist;
            boldStart.current.scale = boldScaleVal.current;
          }
          boldRot.setValue(boldStart.current.rot + (ang - boldStart.current.angle));
          if (boldStart.current.dist > 0) {
            boldScale.setValue(
              clamp(boldStart.current.scale * (dist / boldStart.current.dist), 0.4, 5),
            );
          }
          boldMoved.current = true;
        } else {
          if (boldStart.current.mode !== 'pan') {
            boldStart.current.mode = 'pan';
            boldStart.current.x = boldPanVal.current.x - gs.dx;
            boldStart.current.y = boldPanVal.current.y - gs.dy;
          }
          const offsetY = boldStart.current.y + gs.dy;
          boldPan.setValue({ x: boldStart.current.x + gs.dx, y: offsetY });
          if (Math.abs(gs.dx) + Math.abs(gs.dy) > 6) boldMoved.current = true;
          gestureCallbacksRef.current.hoverDelete(heightRef.current / 2 + offsetY);
        }
      },
      onPanResponderRelease: () => gestureCallbacksRef.current.endDrag(!boldMoved.current),
      onPanResponderTerminate: () => gestureCallbacksRef.current.cancelDrag(),
    }),
  ).current;

  useImperativeHandle(
    ref,
    () => ({
      toggleEditing: () => {
        if (modeRef.current.kind === 'editing') {
          setMode({ kind: 'idle' });
          Keyboard.dismiss();
        } else if (modeRef.current.kind === 'idle') {
          setMode({ kind: 'editing' });
        }
      },
      buildResult: () => ({
        caption: caption.trim(),
        captionMeta: buildCaptionMeta({
          text: caption,
          style,
          y:
            style === 'bar'
              ? barYVal.current / heightRef.current
              : 0.5 + boldPanVal.current.y / heightRef.current,
          x: 0.5 + boldPanVal.current.x / widthRef.current,
          rot: boldRotVal.current,
          scale: boldScaleVal.current,
          colorIdx,
          fontIdx,
        }),
      }),
    }),
    [caption, style, colorIdx, fontIdx],
  );

  const rotateStr = boldRot.interpolate({
    inputRange: [-Math.PI, Math.PI],
    outputRange: ['-180deg', '180deg'],
    extrapolate: 'extend',
  });

  const boldLook = { font: fontIdx, color: CAPTION_COLORS[colorIdx] };
  const hasCaption = caption.trim().length > 0;
  const cycleFont = () => setFontIdx(i => (i + 1) % CAPTION_FONTS.length);

  return (
    <>
      {hasCaption && !isEditing && style === 'bar' && (
        <View pointerEvents="box-none" style={StyleSheet.absoluteFill}>
          <Animated.View
            {...barPan.panHandlers}
            style={[captionStyles.barWrap, styles.barPos, { top: barY }]}
          >
            <Text style={captionStyles.barText}>{caption}</Text>
          </Animated.View>
        </View>
      )}
      {hasCaption && !isEditing && style === 'bold' && (
        <View pointerEvents="box-none" style={[StyleSheet.absoluteFill, styles.center]}>
          {/* Text's typings take no responder events, so the gesture and transform live on a view. */}
          <Animated.View
            {...boldPanResponder.panHandlers}
            style={{
              transform: [
                { translateX: boldPan.x },
                { translateY: boldPan.y },
                { rotate: rotateStr },
                { scale: boldScale },
              ],
            }}
          >
            <Text style={boldTextStyle(boldLook)}>{caption}</Text>
          </Animated.View>
        </View>
      )}

      {isEditing && style === 'bold' && (
        <View pointerEvents="box-none" style={[StyleSheet.absoluteFill, styles.center]}>
          <TextInput
            style={[boldTextStyle(boldLook), styles.boldInput]}
            value={caption}
            onChangeText={setCaption}
            placeholder="Type…"
            placeholderTextColor="rgba(255,255,255,0.5)"
            autoFocus
            multiline
            textAlign="center"
            maxLength={CAPTION_MAX_LENGTH}
          />
        </View>
      )}
      {isEditing && style === 'bar' && (
        <KeyboardAvoidingView
          style={styles.kavRoot}
          behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
          pointerEvents="box-none"
        >
          <View style={styles.spacer} pointerEvents="none" />
          <View style={[captionStyles.barWrap, styles.barEditWrap]}>
            <TextInput
              style={captionStyles.barText}
              value={caption}
              onChangeText={setCaption}
              placeholder="Add a caption…"
              placeholderTextColor="#bbb"
              autoFocus
              multiline
              textAlign="center"
              maxLength={CAPTION_MAX_LENGTH}
            />
          </View>
        </KeyboardAvoidingView>
      )}

      {(hasCaption || isEditing) && (
        <View
          style={[styles.toolCol, { top: insets.top + spacing.sm, right: spacing.lg }]}
          pointerEvents="box-none"
        >
          <PillSelector
            options={STYLE_OPTIONS}
            value={style}
            onChange={setStyle}
            variant="segmented"
          />
          {isEditing && style === 'bold' && (
            <TouchableOpacity
              style={[styles.toolBtn, { borderRadius: radius.lg }]}
              onPress={cycleFont}
            >
              <Text
                style={[
                  styles.toolBtnText,
                  { color: colors.text, fontFamily: CAPTION_FONTS[fontIdx] },
                ]}
              >
                {CAPTION_FONT_LABELS[fontIdx]}
              </Text>
            </TouchableOpacity>
          )}
        </View>
      )}

      {isDragging && (
        <View style={[styles.deleteZone, { top: insets.top + spacing.sm }]} pointerEvents="none">
          <View
            style={[
              styles.deletePill,
              nearDelete && [
                styles.deletePillActive,
                { backgroundColor: colors.error, borderColor: colors.text },
              ],
            ]}
          >
            <Text style={[styles.deleteIcon, { color: colors.text }]}>{'✕'}</Text>
            <Text style={[styles.deleteLabel, { color: colors.text }]}>
              {nearDelete ? 'Release to delete' : 'Drag here to delete'}
            </Text>
          </View>
        </View>
      )}

      {isEditing && style === 'bold' && (
        <View style={styles.colorStrip} pointerEvents="box-none">
          {CAPTION_COLORS.map((c, i) => (
            <TouchableOpacity
              key={c}
              onPress={() => setColorIdx(i)}
              style={[
                styles.swatch,
                { backgroundColor: c },
                i === colorIdx && [styles.swatchActive, { borderColor: colors.text }],
              ]}
            />
          ))}
        </View>
      )}
    </>
  );
}

const styles = StyleSheet.create({
  center: { alignItems: 'center', justifyContent: 'center' },
  toolCol: {
    position: 'absolute',
    alignItems: 'flex-end',
    gap: 10,
    zIndex: 2,
  },
  toolBtn: {
    minWidth: 44,
    height: 40,
    paddingHorizontal: 10,
    backgroundColor: 'rgba(0,0,0,0.5)',
    justifyContent: 'center',
    alignItems: 'center',
  },
  toolBtnText: { fontSize: 14, fontWeight: '700' },
  deleteZone: { position: 'absolute', left: 0, right: 0, alignItems: 'center', zIndex: 3 },
  deletePill: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
    paddingHorizontal: 16,
    paddingVertical: 10,
    borderRadius: 22,
    backgroundColor: 'rgba(0,0,0,0.55)',
    borderWidth: 1,
    borderColor: 'rgba(255,255,255,0.4)',
  },
  deletePillActive: {
    transform: [{ scale: 1.1 }],
  },
  deleteIcon: { fontSize: 16, fontWeight: '900' },
  deleteLabel: { fontSize: 13, fontWeight: '700' },
  barPos: { position: 'absolute', left: 0, right: 0 },
  barEditWrap: { marginBottom: 12 },
  boldInput: { minWidth: 200, paddingHorizontal: 12 },
  colorStrip: {
    position: 'absolute',
    right: 12,
    top: 0,
    bottom: 0,
    justifyContent: 'center',
    alignItems: 'center',
    gap: 12,
    zIndex: 2,
  },
  swatch: {
    width: 26,
    height: 26,
    borderRadius: 13,
    borderWidth: 2,
    borderColor: 'rgba(255,255,255,0.4)',
  },
  swatchActive: { transform: [{ scale: 1.25 }] },
  kavRoot: { position: 'absolute', top: 0, left: 0, right: 0, bottom: 0 },
  spacer: { flex: 1 },
});
