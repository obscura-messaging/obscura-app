import { useCallback, useRef, useState } from 'react';
import { Animated, Easing, useWindowDimensions } from 'react-native';
import type { ViewerGroup, ViewerSlide } from '../domain/viewer';

/** How long one turn of the 3D cube transition takes. */
const CUBE_MS = 300;
/** Perspective distance as a multiple of the screen width. Larger is flatter. */
const CUBE_PERSPECTIVE = 2;

/**
 * Turn a full-screen face by `angle` about a vertical axis half a screen behind the screen centre:
 * one face of a cube as wide as the screen. At 0deg the face is flat; at -90deg it is edge-on at
 * the left; at 90deg edge-on at the right. React Native has no translateZ, so the depth offset is a
 * translateX wrapped in quarter turns: Tz(d) = Ry(90) Tx(-d) Ry(-90).
 */
function cubeFace(width: number, angle: Animated.AnimatedInterpolation<string>) {
  return [
    { perspective: width * CUBE_PERSPECTIVE },
    { rotateY: '90deg' },
    { translateX: width / 2 },
    { rotateY: angle },
    { translateX: -width / 2 },
    { rotateY: '-90deg' },
  ];
}

/** A group's slide as it was when the cube started turning. */
export interface CubeFaceSnapshot {
  group: ViewerGroup<ViewerSlide>;
  storyIdx: number;
  mediaUri: string | null;
}

export interface CubeTransition {
  outgoing: CubeFaceSnapshot;
  direction: 1 | -1;
}

export function useCubeTransition() {
  const [transition, setTransition] = useState<CubeTransition | null>(null);
  const cube = useRef(new Animated.Value(0)).current;
  const { width } = useWindowDimensions();

  const startTransition = useCallback(
    (outgoing: CubeFaceSnapshot, direction: 1 | -1, onComplete?: () => void) => {
      setTransition({ outgoing, direction });
      cube.setValue(0);
      Animated.timing(cube, {
        toValue: 1,
        duration: CUBE_MS,
        easing: Easing.out(Easing.cubic),
        useNativeDriver: true,
      }).start(() => {
        setTransition(null);
        onComplete?.();
      });
    },
    [cube],
  );

  const incomingTransform = transition
    ? {
        transform: cubeFace(
          width,
          cube.interpolate({
            inputRange: [0, 1],
            outputRange: [transition.direction === 1 ? '90deg' : '-90deg', '0deg'],
          }),
        ),
      }
    : undefined;

  const outgoingTransform = transition
    ? {
        transform: cubeFace(
          width,
          cube.interpolate({
            inputRange: [0, 1],
            outputRange: ['0deg', transition.direction === 1 ? '-90deg' : '90deg'],
          }),
        ),
      }
    : undefined;

  return { transition, startTransition, incomingTransform, outgoingTransform };
}
