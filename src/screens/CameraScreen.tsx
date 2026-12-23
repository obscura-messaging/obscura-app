import React, { useRef, useState, useCallback, useEffect, type RefObject } from 'react';
import {
  View,
  Text,
  TouchableOpacity,
  StyleSheet,
  PanResponder,
  Platform,
  type PanResponderInstance,
} from 'react-native';
import {
  Camera,
  useCameraDevice,
  useCameraFormat,
  useMicrophonePermission,
  type CameraDevice,
  type CameraDeviceFormat,
} from 'react-native-vision-camera';
import { useNavigation } from '@react-navigation/native';
import type { NativeStackNavigationProp } from '@react-navigation/native-stack';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import type { MediaType } from '../domain/viewer';
import { useCameraActive } from '../navigation/CameraActiveContext';
import { prewarmAudio } from '../state/media';
import { clamp, touchDist } from '../utils/gesture';
import { FlashIcon, FlipCameraIcon } from '../components/icons';
import { CameraPermissionGate } from '../components/CameraPermissionGate';
import { CaptureButton } from '../components/CaptureButton';
import type { RootStackParamList } from '../navigation/types';
import { useTheme } from '../theme';

/** Keeps the controls clear of the floating tab bar. */
const TAB_BAR_CLEARANCE = Platform.OS === 'ios' ? 96 : 80;

export interface CameraController {
  cameraRef: RefObject<Camera | null>;
  device: CameraDevice | undefined;
  format: CameraDeviceFormat | undefined;
  hasMic: boolean;
  hasCameraPermission: boolean;
  onPermissionChange: (granted: boolean) => void;
  flash: 'off' | 'on';
  zoom: number;
  simulator: boolean;
  panHandlers: PanResponderInstance['panHandlers'];
  flipCamera: () => void;
  toggleFlash: () => void;
  onCapture: (path: string, mediaType: MediaType) => void;
}

export function useCameraController(): CameraController {
  const nav = useNavigation<NativeStackNavigationProp<RootStackParamList>>();
  const { hasPermission: hasMic } = useMicrophonePermission();
  const [hasCameraPermission, setHasCameraPermission] = useState(
    () => Camera.getCameraPermissionStatus() === 'granted',
  );
  const [facing, setFacing] = useState<'front' | 'back'>('back');
  const [flash, setFlash] = useState<'off' | 'on'>('off');
  const [zoom, setZoom] = useState(1);
  const cameraRef = useRef<Camera>(null);
  const device = useCameraDevice(facing);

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

  const onCapture = useCallback(
    (path: string, mediaType: MediaType) => {
      nav.navigate('MediaPreview', { path, mediaType });
    },
    [nav],
  );

  const flipCamera = useCallback(() => {
    setFacing(f => (f === 'back' ? 'front' : 'back'));
    setZoom(1);
  }, []);

  const toggleFlash = useCallback(() => setFlash(f => (f === 'off' ? 'on' : 'off')), []);

  // No camera device (the iOS simulator): render the real chrome over a placeholder so the layout
  // can be worked on, with the shutter producing the native test JPEG instead of a capture.
  const simulator = !device;

  return {
    cameraRef,
    device,
    format,
    hasMic,
    hasCameraPermission,
    onPermissionChange: setHasCameraPermission,
    flash,
    zoom,
    simulator,
    panHandlers: pan.panHandlers,
    flipCamera,
    toggleFlash,
    onCapture,
  };
}

/** Layer 0: anchored live viewfinder underneath the tab pager. */
export function CameraPreview({ controller }: { controller: CameraController }) {
  const { colors } = useTheme();
  const cameraActive = useCameraActive();

  return (
    <View style={[StyleSheet.absoluteFill, { backgroundColor: colors.bg }]}>
      {controller.device ? (
        controller.hasCameraPermission && (
          <Camera
            ref={controller.cameraRef}
            style={StyleSheet.absoluteFill}
            device={controller.device}
            format={controller.format}
            isActive={cameraActive}
            photo={true}
            video={true}
            audio={controller.hasMic}
            fps={30}
            videoBitRate="low"
            photoQualityBalance="speed"
            zoom={controller.zoom}
          />
        )
      ) : (
        <View style={[StyleSheet.absoluteFill, cs.simPreview]}>
          <Text style={[cs.simPreviewText, { color: colors.textDim }]}>
            No camera on this simulator
          </Text>
        </View>
      )}
    </View>
  );
}

/** Layer 1 (Page 1): transparent camera controls and pinch-to-zoom responder over the viewfinder. */
export function CameraControls({ controller }: { controller: CameraController }) {
  const { colors } = useTheme();
  const insets = useSafeAreaInsets();

  const controls = (
    <View style={cs.container}>
      <View style={StyleSheet.absoluteFill} {...controller.panHandlers} />

      <View style={cs.overlay} pointerEvents="box-none">
        <View style={[cs.bottomControls, { paddingBottom: insets.bottom + TAB_BAR_CLEARANCE }]}>
          <View style={cs.controlsRow}>
            <TouchableOpacity
              style={cs.flashBtn}
              onPress={controller.toggleFlash}
              accessibilityLabel="Toggle flash"
            >
              <FlashIcon
                size={26}
                color={controller.flash === 'on' ? colors.accent : '#fff'}
                on={controller.flash === 'on'}
              />
            </TouchableOpacity>

            <CaptureButton
              cameraRef={controller.cameraRef}
              flash={controller.flash}
              simulator={controller.simulator}
              onCapture={controller.onCapture}
            />

            <TouchableOpacity
              style={cs.flipBtn}
              onPress={controller.flipCamera}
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
  return controller.simulator ? (
    controls
  ) : (
    <CameraPermissionGate
      message="Camera access needed"
      onPermissionChange={controller.onPermissionChange}
    >
      {controls}
    </CameraPermissionGate>
  );
}

const cs = StyleSheet.create({
  container: { flex: 1, backgroundColor: 'transparent' },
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
  simPreview: { backgroundColor: '#1c1c1e', justifyContent: 'center', alignItems: 'center' },
  simPreviewText: { fontSize: 14 },
});
