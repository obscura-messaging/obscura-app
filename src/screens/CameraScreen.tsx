import React, { useRef, useState, useCallback, useEffect, useLayoutEffect } from 'react';
import {
  View,
  Text,
  TouchableOpacity,
  Pressable,
  StyleSheet,
  PanResponder,
  Animated,
  Platform,
} from 'react-native';
import {
  Camera,
  useCameraDevice,
  useCameraFormat,
  useMicrophonePermission,
} from 'react-native-vision-camera';
import { useNavigation } from '@react-navigation/native';
import type { NativeStackNavigationProp } from '@react-navigation/native-stack';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useCameraActive } from '../navigation/CameraActiveContext';
import { createTestCapture, discardCapture, prewarmAudio } from '../state/sendMedia';
import { logError } from '../utils/log';
import { toPath } from '../utils/files';
import { clamp, touchDist } from '../utils/gesture';
import { FlashIcon, FlipCameraIcon } from '../components/icons';
import { CameraPermissionGate } from '../components/CameraPermissionGate';
import { MainHeaderOverlay } from '../components/MainHeaderOverlay';
import type { RootStackParamList } from '../navigation/types';
import { colors } from '../styles';

/** Holding the shutter longer than this records video instead of taking a photo. */
const HOLD_TO_RECORD_MS = 220;

/** Keeps the controls clear of the floating tab bar. */
const TAB_BAR_CLEARANCE = Platform.OS === 'ios' ? 96 : 80;

export function CameraScreen() {
  const nav = useNavigation<NativeStackNavigationProp<RootStackParamList>>();
  const { hasPermission: hasMic } = useMicrophonePermission();
  const insets = useSafeAreaInsets();
  const [facing, setFacing] = useState<'front' | 'back'>('back');
  const [flash, setFlash] = useState<'off' | 'on'>('off');
  const [zoom, setZoom] = useState(1);
  const [recording, setRecording] = useState(false);
  const camera = useRef<Camera>(null);
  const device = useCameraDevice(facing);

  const cameraActive = useCameraActive();

  // Without a cap VisionCamera picks a 120 fps format: slow to start recording, huge files.
  const format = useCameraFormat(device, [
    { fps: 30 },
    { videoResolution: { width: 1920, height: 1080 } },
    { photoResolution: { width: 1920, height: 1080 } },
  ]);

  // Re-warmed after each recording, because VisionCamera deactivates the audio session.
  useEffect(() => {
    prewarmAudio();
  }, []);

  // Read by the PanResponder, which is created once.
  const zoomRef = useRef(1);
  zoomRef.current = zoom;
  const deviceRef = useRef(device);
  deviceRef.current = device;

  // Pinch to zoom. Claims only two-finger moves so one-finger swipes reach the tab pager.
  const gesture = useRef({ startDist: 0, startZoom: 1 });
  const pan = useRef(
    PanResponder.create({
      onStartShouldSetPanResponder: () => false,
      onMoveShouldSetPanResponder: e => e.nativeEvent.touches.length === 2,
      onPanResponderMove: e => {
        const touches = e.nativeEvent.touches;
        if (touches.length !== 2) return;
        const dev = deviceRef.current;
        if (!dev) return;
        if (!gesture.current.startDist) {
          gesture.current.startDist = touchDist(touches);
          gesture.current.startZoom = zoomRef.current;
          return;
        }
        const ratio = touchDist(touches) / gesture.current.startDist;
        setZoom(clamp(gesture.current.startZoom * ratio, dev.minZoom, dev.maxZoom));
      },
      onPanResponderRelease: () => {
        gesture.current.startDist = 0;
      },
      onPanResponderTerminate: () => {
        gesture.current.startDist = 0;
      },
    }),
  ).current;

  const takePhoto = useCallback(async () => {
    if (!camera.current) return;
    try {
      const photo = await camera.current.takePhoto({ flash });
      nav.navigate('PhotoPreview', { path: toPath(photo.path), mediaType: 'photo' });
    } catch (e) {
      logError('takePhoto', e);
    }
  }, [flash, nav]);

  const holdTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const didRecord = useRef(false);
  const recordingCamera = useRef<Camera | null>(null);
  const mounted = useRef(true);

  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (holdTimer.current) {
        clearTimeout(holdTimer.current);
        holdTimer.current = null;
      }
      const activeCamera = recordingCamera.current;
      if (activeCamera) {
        recordingCamera.current = null;
        didRecord.current = false;
        activeCamera.stopRecording().catch(e => logError('stopRecording.unmount', e));
      }
    };
  }, []);

  // Native-driven so the press shows while the capture is still running.
  const shutterScale = useRef(new Animated.Value(1)).current;
  const animateShutter = useCallback(
    (to: number) => {
      Animated.spring(shutterScale, {
        toValue: to,
        useNativeDriver: true,
        speed: 40,
        bounciness: 6,
      }).start();
    },
    [shutterScale],
  );

  const startRecording = useCallback(() => {
    const activeCamera = camera.current;
    if (!activeCamera || !mounted.current) return;
    recordingCamera.current = activeCamera;
    setRecording(true);
    activeCamera.startRecording({
      // iOS defaults to HEVC, which Android does not reliably decode.
      videoCodec: 'h264',
      onRecordingFinished: video => {
        recordingCamera.current = null;
        prewarmAudio();
        if (!mounted.current) {
          discardCapture(toPath(video.path));
          return;
        }
        setRecording(false);
        nav.navigate('PhotoPreview', { path: toPath(video.path), mediaType: 'video' });
      },
      onRecordingError: e => {
        recordingCamera.current = null;
        prewarmAudio();
        if (mounted.current) setRecording(false);
        logError('record', e);
      },
    });
  }, [nav]);

  const stopRecording = useCallback(async () => {
    try {
      await (recordingCamera.current ?? camera.current)?.stopRecording();
    } catch (e) {
      logError('stopRecording', e);
    }
  }, []);

  const onShutterPressIn = () => {
    animateShutter(0.88);
    didRecord.current = false;
    if (holdTimer.current) clearTimeout(holdTimer.current);
    holdTimer.current = setTimeout(() => {
      holdTimer.current = null;
      didRecord.current = true;
      startRecording();
    }, HOLD_TO_RECORD_MS);
  };
  const onShutterPressOut = () => {
    animateShutter(1);
    if (holdTimer.current) {
      clearTimeout(holdTimer.current);
      holdTimer.current = null;
    }
    if (didRecord.current) stopRecording();
    else takePhoto();
  };

  const flipCamera = () => {
    setFacing(f => (f === 'back' ? 'front' : 'back'));
    setZoom(1);
  };
  const toggleFlash = () => setFlash(f => (f === 'off' ? 'on' : 'off'));

  // Emulators without a camera get a synthesized JPEG.
  const takeTestPhoto = useCallback(async () => {
    try {
      const path = await createTestCapture();
      nav.navigate('PhotoPreview', { path, mediaType: 'photo' });
    } catch (e) {
      logError('takeTestPhoto', e);
    }
  }, [nav]);

  // No camera device (the iOS simulator): render the real chrome over a placeholder so the layout
  // can be worked on, with the shutter producing the native test JPEG instead of a capture.
  const simulator = !device;

  const screen = (
    <View style={cs.container}>
      {device ? (
        <Camera
          ref={camera}
          style={StyleSheet.absoluteFill}
          device={device}
          format={format}
          isActive={cameraActive}
          photo={true}
          video={true}
          audio={hasMic}
          fps={30}
          videoBitRate="low"
          photoQualityBalance="speed"
          zoom={zoom}
        />
      ) : (
        <View style={[StyleSheet.absoluteFill, cs.simPreview]}>
          <Text style={cs.simPreviewText}>No camera on this simulator</Text>
        </View>
      )}
      <MainHeaderOverlay camera={true} />

      <View style={StyleSheet.absoluteFill} {...pan.panHandlers} />

      <View style={cs.overlay} pointerEvents="box-none">
        <View style={[cs.bottomControls, { paddingBottom: insets.bottom + TAB_BAR_CLEARANCE }]}>
          <View style={cs.controlsRow}>
            <TouchableOpacity
              style={cs.flashBtn}
              onPress={toggleFlash}
              accessibilityLabel="Toggle flash"
            >
              <FlashIcon
                size={26}
                color={flash === 'on' ? colors.accent : '#fff'}
                on={flash === 'on'}
              />
            </TouchableOpacity>

            <Animated.View style={{ transform: [{ scale: shutterScale }] }}>
              <Pressable
                onPressIn={simulator ? () => animateShutter(0.88) : onShutterPressIn}
                onPressOut={
                  simulator
                    ? () => {
                        animateShutter(1);
                        takeTestPhoto();
                      }
                    : onShutterPressOut
                }
                style={[cs.captureBtn, recording && cs.captureBtnActive]}
                accessibilityLabel="Capture"
              >
                <View style={[cs.captureBtnInner, recording && cs.captureBtnInnerActive]} />
              </Pressable>
            </Animated.View>

            <TouchableOpacity
              style={cs.flipBtn}
              onPress={flipCamera}
              accessibilityLabel="Flip camera"
            >
              <FlipCameraIcon size={30} color="#fff" />
            </TouchableOpacity>
          </View>
        </View>
      </View>
    </View>
  );

  // The permission gate only makes sense when there is a camera to ask for.
  return simulator ? (
    screen
  ) : (
    <CameraPermissionGate message="Camera access needed">{screen}</CameraPermissionGate>
  );
}

const cs = StyleSheet.create({
  container: { flex: 1, backgroundColor: '#000' },
  overlay: { ...StyleSheet.absoluteFill, justifyContent: 'flex-end' },
  bottomControls: { paddingBottom: 16, paddingHorizontal: 24 },
  controlsRow: { alignItems: 'center', justifyContent: 'center' },
  flashBtn: {
    position: 'absolute',
    left: 8,
    width: 52,
    height: 52,
    borderRadius: 26,
    justifyContent: 'center',
    alignItems: 'center',
    backgroundColor: 'rgba(0,0,0,0.28)',
  },
  flipBtn: {
    position: 'absolute',
    right: 8,
    width: 52,
    height: 52,
    borderRadius: 26,
    justifyContent: 'center',
    alignItems: 'center',
    backgroundColor: 'rgba(0,0,0,0.28)',
  },
  captureBtn: {
    width: 84,
    height: 84,
    borderRadius: 42,
    borderWidth: 5,
    borderColor: '#fff',
    justifyContent: 'center',
    alignItems: 'center',
  },
  captureBtnActive: { borderColor: colors.error },
  captureBtnInner: { width: 68, height: 68, borderRadius: 34, backgroundColor: '#fff' },
  captureBtnInnerActive: { width: 34, height: 34, borderRadius: 8, backgroundColor: colors.error },
  simPreview: { backgroundColor: '#1c1c1e', justifyContent: 'center', alignItems: 'center' },
  simPreviewText: { color: '#555', fontSize: 14 },
});
