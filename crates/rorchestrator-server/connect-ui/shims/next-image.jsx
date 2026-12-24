export default function Image({
  src,
  alt = "",
  unoptimized,
  priority,
  fill,
  loader,
  placeholder,
  blurDataURL,
  quality,
  style,
  ...rest
}) {
  const finalStyle = fill
    ? { position: "absolute", inset: 0, width: "100%", height: "100%", ...style }
    : style;
  return <img src={src} alt={alt} style={finalStyle} {...rest} />;
}
